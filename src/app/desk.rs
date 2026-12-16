//! The desktop is an internal tab. No web origin or JavaScript gets access to the pipe.
use super::{AppWindow, Page};
use serde::Deserialize;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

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

const FRAME: usize = 1280 * 720 * 4;

fn receive(mut pipe: impl Read) -> Result<(Reply, Vec<u8>), String> {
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
    let mut pixels = vec![0; reply.pixels];
    pipe.read_exact(&mut pixels).map_err(|e| e.to_string())?;
    Ok((reply, pixels))
}

#[cfg(windows)]
fn call(request: &str) -> Result<(Reply, Vec<u8>), String> {
    use std::os::windows::fs::OpenOptionsExt;
    let root = std::env::var_os("ProgramFiles").ok_or("Windows program folder unavailable")?;
    let pair = std::path::PathBuf::from(root).join(r"TachyonDesk\pair.json");
    let file = std::fs::read(pair).map_err(|_| "Set up the Windows desktop companion first.")?;
    let pair: serde_json::Value = serde_json::from_slice(&file).map_err(|e| e.to_string())?;
    let key = pair["pipe"]
        .as_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("The desktop pairing is invalid.")?;
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(0x10000) // SECURITY_IDENTIFICATION, never let the worker impersonate us
        .open(format!(r"\\.\pipe\TachyonDesk-{key}"))
        .map_err(|e| format!("Start the paired Windows session. {e}"))?;
    writeln!(pipe, "{request}").map_err(|e| e.to_string())?;
    receive(pipe)
}

#[cfg(not(windows))]
fn call(_: &str) -> Result<(Reply, Vec<u8>), String> {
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

pub(super) fn saved_name() -> String {
    let file = super::Paths::detect().root.join("desk-name.txt");
    display_name(&std::fs::read_to_string(file).unwrap_or_default())
}

pub(super) fn connect(ui: &AppWindow) {
    use std::cell::RefCell;
    let weak = ui.as_weak();
    let pending = Arc::new(AtomicBool::new(false));
    let epoch = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let queue = RefCell::new(None::<mpsc::SyncSender<(String, bool)>>);
    ui.on_desk_action(move |verb, x, y, key| {
        let view = verb == "view";
        let Some(ui) = weak.upgrade() else { return };
        if verb == "rename" {
            let label = display_name(&key);
            let file = super::Paths::detect().root.join("desk-name.txt");
            if let Err(e) = std::fs::write(file, &label) {
                ui.set_desk_error(format!("Could not rename the desktop. {e}").into());
            }
            ui.set_desk_name(label.into());
            return;
        }
        if view
            && ((!ui.get_desk_mode().is_empty() && ui.window().is_minimized())
                || pending.swap(true, Ordering::Relaxed))
        {
            return;
        }
        let mut channel = queue.borrow_mut();
        if verb == "leave" {
            epoch.fetch_add(1, Ordering::Relaxed);
            pending.store(false, Ordering::Relaxed);
            if ui.get_desk_mode() != "human" {
                channel.take();
                return;
            }
        }
        let tx = channel.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel::<(String, bool)>(48);
            let weak = weak.clone();
            let pending = pending.clone();
            let epoch = epoch.clone();
            let generation = epoch.load(Ordering::Relaxed);
            std::thread::spawn(move || {
                let mut stamp = None::<String>;
                for (request, view) in rx {
                    let result = if view {
                        call(&serde_json::json!({"viewer":"view","stamp":stamp}).to_string())
                    } else {
                        call(&request)
                    };
                    if generation != epoch.load(Ordering::Relaxed) {
                        continue;
                    }
                    if view {
                        stamp = result
                            .as_ref()
                            .ok()
                            .and_then(|(state, _)| state.stamp.clone());
                        pending.store(false, Ordering::Relaxed);
                    }
                    let epoch = epoch.clone();
                    if weak
                        .upgrade_in_event_loop(move |ui| {
                            if ui.get_page() != Page::Desk
                                || generation != epoch.load(Ordering::Relaxed)
                            {
                                return;
                            }
                            match result {
                                Ok((state, pixels)) => {
                                    ui.set_desk_mode(state.mode.into());
                                    ui.set_desk_task(state.task.into());
                                    ui.set_desk_error(state.error.into());
                                    if !pixels.is_empty() {
                                        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                                            &pixels, 1280, 720,
                                        );
                                        ui.set_desk_image(Image::from_rgba8(buf));
                                    }
                                }
                                Err(e) => {
                                    ui.set_desk_mode("".into());
                                    ui.set_desk_image(Image::default());
                                    ui.set_desk_task("".into());
                                    ui.set_desk_error(e.into());
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            tx
        });
        if verb == "move" && pending.load(Ordering::Relaxed) {
            return;
        }
        let request = serde_json::json!({"viewer":verb.as_str(),"x":x,"y":y,"key":key.as_str()});
        if tx.try_send((request.to_string(), view)).is_err() {
            if view {
                pending.store(false, Ordering::Relaxed);
            }
            ui.set_desk_error("Desktop input queue full. Pause and try again.".into());
        }
        if verb == "leave" {
            channel.take();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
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
