//! The desktop is an internal tab. No web origin or JavaScript gets access to the pipe.
use super::{AppWindow, Page};
use serde::Deserialize;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    task: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    pixels: usize,
    stamp: Option<String>,
}

type Frame = SharedPixelBuffer<Rgba8Pixel>;
type Update = Result<(Reply, Option<Frame>), String>;
const FRAME: usize = 1280 * 720 * 4;

fn receive(mut pipe: impl Read) -> Update {
    let mut size = [0; 4];
    pipe.read_exact(&mut size).map_err(|e| e.to_string())?;
    let size = u32::from_le_bytes(size) as usize;
    if size > 8192 {
        return Err("Invalid desktop response".into());
    }
    let mut header = vec![0; size];
    pipe.read_exact(&mut header).map_err(|e| e.to_string())?;
    let reply: Reply = serde_json::from_slice(&header).map_err(|e| e.to_string())?;
    if reply.pixels != 0 && reply.pixels != FRAME {
        return Err("Unexpected desktop size".into());
    }
    let pixels = if reply.pixels == 0 {
        None
    } else {
        let mut frame = Frame::new(1280, 720);
        pipe.read_exact(frame.make_mut_bytes())
            .map_err(|e| e.to_string())?;
        Some(frame)
    };
    Ok((reply, pixels))
}

pub(super) fn slot(url: &str) -> Option<i32> {
    match url {
        "tachyon://desk" => Some(1),
        "tachyon://desk/2" => Some(2),
        "tachyon://desk/3" => Some(3),
        "tachyon://desk/4" => Some(4),
        _ => None,
    }
}

#[cfg(windows)]
fn endpoint(number: i32) -> Result<String, String> {
    let root = std::env::var_os("ProgramFiles").ok_or("Windows program folder unavailable")?;
    let filename = if number == 1 {
        "pair.json".into()
    } else {
        format!("pair{number}.json")
    };
    let pair = std::path::PathBuf::from(root)
        .join("TachyonDesk")
        .join(filename);
    let file = std::fs::read(pair).map_err(|_| "Set up the Windows desktop companion first.")?;
    let pair: serde_json::Value = serde_json::from_slice(&file).map_err(|e| e.to_string())?;
    if pair["slot"].as_i64().unwrap_or(1) != i64::from(number) {
        return Err("The desktop number doesn't match its pairing.".into());
    }
    let key = pair["pipe"]
        .as_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("The desktop pairing is invalid.")?;
    Ok(format!(r"\\.\pipe\TachyonDesk-{key}"))
}

#[cfg(windows)]
fn call(pipe_name: &str, request: &str) -> Update {
    use std::os::windows::fs::OpenOptionsExt;
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(0x10000) // SECURITY_IDENTIFICATION, never let the worker impersonate us
        .open(pipe_name)
        .map_err(|e| format!("Start the paired Windows session. {e}"))?;
    writeln!(pipe, "{request}").map_err(|e| e.to_string())?;
    receive(pipe)
}

#[cfg(not(windows))]
fn endpoint(_: i32) -> Result<String, String> {
    Err("Desktop control requires Windows.".into())
}

#[cfg(not(windows))]
fn call(_: &str, _: &str) -> Update {
    Err("Desktop control requires Windows.".into())
}

fn display_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    if clean.is_empty() {
        "Tachyon Desk".into()
    } else {
        clean
    }
}

fn name_file(number: i32) -> std::path::PathBuf {
    let root = super::Paths::detect().root;
    if number == 1 {
        root.join("desk-name.txt")
    } else {
        root.join(format!("desk-name-{number}.txt"))
    }
}

fn label(number: i32, name: &str) -> String {
    if number != 1 && name.trim().is_empty() {
        format!("Tachyon Desk {number}")
    } else {
        display_name(name)
    }
}

thread_local! {
    static NAMES: std::cell::RefCell<std::collections::BTreeMap<i32, slint::SharedString>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

pub(super) fn saved_name(number: i32) -> slint::SharedString {
    NAMES.with_borrow_mut(|names| {
        names
            .entry(number)
            .or_insert_with(|| {
                label(
                    number,
                    &std::fs::read_to_string(name_file(number)).unwrap_or_default(),
                )
                .into()
            })
            .clone()
    })
}

pub(super) fn hide(ui: &AppWindow) {
    ui.invoke_desk_action("leave".into(), 0., 0., "".into());
    ui.set_desk_image(Image::default());
    ui.set_desk_mode("".into());
    ui.set_desk_task("".into());
}

// One reader per visible viewer. Cancel also invalidates replies queued on the UI thread.
struct Viewer {
    commands: mpsc::SyncSender<String>,
    closed: Arc<AtomicBool>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

fn cadence(still: u32) -> Duration {
    Duration::from_millis(125u64 << (still / 4).min(3))
}

fn stream(ui: slint::Weak<AppWindow>, number: i32) -> Viewer {
    let (commands, rx) = mpsc::sync_channel::<String>(48);
    let viewer = Viewer {
        commands,
        closed: Arc::new(AtomicBool::new(false)),
    };
    let closed = viewer.closed.clone();
    std::thread::spawn(move || {
        let pipe = endpoint(number);
        let mut stamp = None::<String>;
        let mut last: Option<(String, String)> = None;
        let mut still = 0u32;
        let mut next = Instant::now();
        let mut earliest = next;
        let awaiting_draw = Arc::new(AtomicBool::new(false));
        // Input interrupts the frame interval. A static picture drops from 8 to 1 fps.
        loop {
            let now = Instant::now();
            let command = if next <= now && !awaiting_draw.load(Ordering::Acquire) {
                None
            } else {
                match rx.recv_timeout(next.saturating_duration_since(now)) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                }
            };
            if closed.load(Ordering::Acquire) {
                break;
            }
            let view = command.is_none();
            if view && awaiting_draw.load(Ordering::Acquire) {
                next = Instant::now() + cadence(0);
                continue;
            }
            let request = command
                .unwrap_or_else(|| serde_json::json!({"viewer":"view","stamp":stamp}).to_string());
            let result = match &pipe {
                Ok(path) => call(path, &request),
                Err(message) => Err(message.clone()),
            };
            if closed.load(Ordering::Acquire) {
                break;
            }
            let failed = match &result {
                Ok((state, pixels)) => {
                    let failed = state.mode.is_empty();
                    if view {
                        stamp.clone_from(&state.stamp);
                        still = if pixels.is_none() {
                            still.saturating_add(1)
                        } else {
                            0
                        };
                        earliest = now + cadence(0);
                        next = now + cadence(still);
                    } else {
                        still = 0;
                        next = earliest;
                    }
                    if !failed
                        && pixels.is_none()
                        && last
                            .as_ref()
                            .is_some_and(|(mode, task)| mode == &state.mode && task == &state.task)
                    {
                        continue;
                    }
                    last = Some((state.mode.clone(), state.task.clone()));
                    failed
                }
                Err(_) => true,
            };
            let cancelled = closed.clone();
            let drawing = awaiting_draw.clone();
            if view {
                drawing.store(true, Ordering::Release);
            }
            if ui
                .upgrade_in_event_loop(move |ui| {
                    if cancelled.load(Ordering::Acquire)
                        || ui.get_page() != Page::Desk
                        || ui.get_desk_slot() != number
                    {
                        return;
                    }
                    if failed {
                        hide(&ui);
                        let message = match result {
                            Ok((state, _)) => state.error,
                            Err(error) => error,
                        };
                        ui.set_desk_error(message.into());
                    } else if let Ok((state, pixels)) = result {
                        ui.set_desk_mode(state.mode.into());
                        ui.set_desk_task(state.task.into());
                        ui.set_desk_error(state.error.into());
                        if let Some(frame) = pixels {
                            ui.set_desk_image(Image::from_rgba8(frame));
                        }
                    }
                    if view {
                        drawing.store(false, Ordering::Release);
                    }
                })
                .is_err()
                || failed
            {
                break;
            }
        }
        // If the operator left mid-drag, release the pointer and leave the agent paused. Should
        // that fail, a button may still be held down there, so the user hears how to let go.
        if let (Some((mode, _)), Ok(path)) = (last, pipe) {
            if mode == "human" {
                if let Err(error) = call(&path, r#"{"viewer":"leave"}"#) {
                    let _ = slint::invoke_from_event_loop(move || {
                        let problem = super::Problem::new(
                            super::notices::Topic::Desk,
                            format!(
                                "{} may still be holding a mouse button or key down. Open it and \
                                 press Esc to let go.",
                                saved_name(number)
                            ),
                            format!("Could not release desktop input: {error}"),
                        );
                        super::post(super::Event::Problem(problem))
                    });
                }
            }
        }
    });
    viewer
}

pub(super) fn connect(ui: &AppWindow) {
    #[cfg(windows)]
    {
        ui.set_pc_access_available(true);
        ui.on_pc_allowed(|mode| crate::platform::pc_allowed(mode.as_str()));
        let weak = ui.as_weak();
        ui.on_set_pc_allowed(move |mode, enabled| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let error = crate::platform::set_pc_allowed(mode.as_str(), enabled).err();
            ui.set_pc_access_error(error.unwrap_or_default().into());
            crate::platform::pc_allowed(mode.as_str())
        });
    }
    let weak = ui.as_weak();
    let viewer = std::cell::RefCell::new(None::<Viewer>);
    ui.on_desk_action(move |verb, x, y, key| {
        let Some(ui) = weak.upgrade() else { return };
        match verb.as_str() {
            "rename" => {
                let number = ui.get_desk_slot();
                let label = label(number, &key);
                let file = name_file(number);
                if let Err(e) = std::fs::write(file, &label) {
                    ui.set_desk_error(format!("Could not rename the desktop. {e}").into());
                    ui.set_desk_name(saved_name(number));
                    return;
                }
                NAMES.with_borrow_mut(|names| names.insert(number, label.as_str().into()));
                ui.set_desk_name(label.into());
            }
            "view" => {
                viewer
                    .borrow_mut()
                    .get_or_insert_with(|| stream(weak.clone(), ui.get_desk_slot()));
            }
            "leave" => {
                viewer.borrow_mut().take();
            }
            _ => {
                let current = viewer.borrow();
                let Some(v) = current.as_ref() else {
                    return;
                };
                let request =
                    serde_json::json!({"viewer":verb.as_str(),"x":x,"y":y,"key":key.as_str()});
                if v.commands.try_send(request.to_string()).is_err() {
                    ui.set_desk_error("Desktop input queue full. Pause and try again.".into());
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbered_desks_have_distinct_local_routes_and_names() {
        assert_eq!(slot("tachyon://desk"), Some(1));
        assert_eq!(slot("tachyon://desk/2"), Some(2));
        assert_eq!(slot("tachyon://desk/5"), None);
        assert_eq!(slot("tachyon://desk/../2"), None);
        assert_eq!(slot("https://desk/2"), None);
        assert_eq!(label(2, ""), "Tachyon Desk 2");
        assert_eq!(label(2, "Studio"), "Studio");
    }

    #[test]
    fn only_a_changing_picture_needs_full_cadence() {
        assert_eq!(cadence(0).as_millis(), 125);
        assert_eq!(cadence(4).as_millis(), 250);
        assert_eq!(cadence(u32::MAX).as_millis(), 1000);
    }

    #[test]
    fn name_is_optional_and_bounded() {
        assert_eq!(display_name(" \t"), "Tachyon Desk");
        assert_eq!(display_name("  Studio\n "), "Studio");
        assert_eq!(display_name(&"x".repeat(48)).len(), 32);
    }

    #[test]
    fn bounded_view_reply() {
        let packet = |body: &[u8]| [(body.len() as u32).to_le_bytes().as_slice(), body].concat();
        assert_eq!(
            receive(&packet(br#"{"mode":"human"}"#)[..]).unwrap().0.mode,
            "human"
        );
        for bad in [
            br#"{"pixels":4}"#.as_slice(),
            br#"{"pixels":3686400}"#,
            b"{}{}",
        ] {
            assert!(receive(&packet(bad)[..]).is_err());
        }
        assert!(receive(&[255u8; 4][..]).is_err());
    }
}
