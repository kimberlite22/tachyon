//! Optional local RDP transport for Desk. One process per live desktop, no listening socket.
#![forbid(unsafe_code)]
mod approval;
mod audio;
use approval::{Request, Viewer};
use audio::Sound;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ironrdp_connector::{
    ClientConnector, Config, ConnectorError, ConnectorErrorExt, ConnectorResult, Credentials,
    DesktopSize, ServerName, State, connection_activation::ConnectionActivationState,
    sspi::generator::NetworkRequest,
};
use ironrdp_core::WriteBuf;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::{
    gcc,
    rdp::capability_sets::{MajorPlatformType, RailSupportLevel},
};
use ironrdp_rdpdr::{NoopRdpdrBackend, Rdpdr};
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndDvc, RdpsndDvcState};
use ironrdp_session::{ActiveStageBuilder, ActiveStageOutput, image::DecodedImage};
use ironrdp_tokio::{
    FramedWrite, NetworkClient, TokioFramed, connect_begin, connect_finalize, mark_as_upgraded,
    single_sequence_step,
};
use serde::Deserialize;
use std::io::{BufRead, Write};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, &'static str>;

struct Local;
impl NetworkClient for Local {
    async fn send(&mut self, _: &NetworkRequest) -> ConnectorResult<Vec<u8>> {
        Err(ConnectorError::general("Only local sign-in is supported"))
    }
}

#[derive(Deserialize)]
struct Start {
    slot: u8,
    user: String,
    domain: String,
    client: String,
    key: String,
}

fn connector(
    s: &Start,
    local: std::net::SocketAddr,
    worker: &std::path::Path,
    sound: Sound,
) -> Result<ClientConnector> {
    let dir = worker.parent().ok_or("Missing program directory")?;
    if !(1..=4).contains(&s.slot)
        || s.client.is_empty()
        || s.client.len() > 15
        || !s
            .client
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || s.user.is_empty()
        || !worker.is_file()
    {
        return Err("Invalid local desktop configuration");
    }
    let config = Config {
        desktop_size: DesktopSize {
            width: 1280,
            height: 720,
        },
        monitor_layout: None,
        desktop_scale_factor: 100,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: s.user.clone(),
            password: String::new(),
        },
        domain: Some(s.domain.clone()),
        client_build: 19045,
        client_name: s.client.clone(),
        keyboard_type: gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0x409,
        connection_type: gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: format!("\"{}\"", worker.display()),
        work_dir: dir.display().to_string(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::WINDOWS,
        hardware_id: None,
        request_data: None,
        autologon: true,
        enable_audio_playback: true,
        enable_audio_capture: false,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
    };
    let audio = RdpsndDvcState::new(Box::new(sound.clone()));
    let channels = DrdynvcClient::new()
        .with_dynamic_channel(audio.channel())
        .with_dynamic_channel(audio.lossy_channel());
    // Windows needs the RDPDR handshake for playback. Announce no client devices.
    let devices = Rdpdr::new(Box::new(NoopRdpdrBackend), s.client.clone());
    Ok(ClientConnector::new(config, local)
        .with_static_channel(devices)
        .with_static_channel(channels)
        .with_static_channel(Rdpsnd::new(Box::new(sound))))
}

fn reply(line: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|_| out.flush())
        .map_err(|_| "Host closed")
}

fn read() -> Result<String> {
    let mut line = String::new();
    if std::io::stdin()
        .read_line(&mut line)
        .map_err(|_| "Input failed")?
        == 0
        || line.len() > 16384
    {
        return Err("Missing start parameters");
    }
    Ok(line)
}

async fn run() -> Result<()> {
    let start: Start = serde_json::from_str(&read()?).map_err(|_| "Invalid launch request")?;
    let address = std::net::Ipv4Addr::new(127, 76, 33, start.slot);
    let stream = TcpStream::connect((address, 3389))
        .await
        .map_err(|_| "Local Remote Desktop is unavailable")?;
    let local = stream.local_addr().map_err(|_| "No local address")?;
    let sound = Sound::default();
    let worker = std::env::current_exe()
        .map_err(|_| "No executable path")?
        .with_file_name("TachyonDesk.exe");
    let mut connector = connector(&start, local, &worker, sound.clone())?;
    let mut socket = TokioFramed::new(stream);
    let begin = connect_begin(&mut socket, &mut connector)
        .await
        .map_err(|_| "RDP negotiation failed")?;
    // The local service has a self-signed certificate. Pin to the public key from the Windows
    // machine certificate store before even requesting a password from the parent.
    let server = address.to_string();
    let (tls, cert) = ironrdp_tls::upgrade(socket.into_inner_no_leftover(), &server)
        .await
        .map_err(|_| "RDP TLS failed")?;
    let key =
        ironrdp_tls::extract_tls_server_public_key(&cert).ok_or("Missing local RDP certificate")?;
    if key.is_empty() || B64.encode(key) != start.key {
        return Err("Local RDP certificate did not match");
    }
    reply("verified")?;
    let secret = Zeroizing::new(read()?);
    let password: String = serde_json::from_str(&secret).map_err(|_| "Missing Windows sign-in")?;
    drop(secret);
    connector.config.credentials = Credentials::UsernamePassword {
        username: start.user,
        password,
    };
    let upgraded = mark_as_upgraded(begin, &mut connector);
    let mut socket = TokioFramed::new(tls);
    let mut connection = timeout(
        Duration::from_secs(30),
        connect_finalize(
            upgraded,
            connector,
            &mut socket,
            &mut Local,
            ServerName::new(server.as_str()),
            key.to_vec(),
            None,
        ),
    )
    .await
    .map_err(|_| "RDP sign-in timed out")?
    .map_err(|_| "Windows rejected the desktop connection")?
    .into_connected()
    .map_err(|_| "RDP redirection refused")?;
    let (io, user) = (connection.io_channel_id, connection.user_channel_id);
    let mut stage = ActiveStageBuilder {
        static_channels: std::mem::take(&mut connection.static_channels),
        io_channel_id: io,
        user_channel_id: user,
        message_channel_id: connection.message_channel_id,
        share_id: connection.share_id,
        compression_type: connection.compression_type,
        enable_server_pointer: false,
        pointer_software_rendering: false,
    }
    .build();
    let mut image = DecodedImage::new(PixelFormat::RgbA32, 1280, 720);
    reply("connected")?;
    // No audio buffer or timer when nobody is listening. The parent owns this process.
    let (tx, mut requests) = tokio::sync::mpsc::channel::<Request>(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(|line| line.ok()) {
            let Some(request) = Request::parse(&line) else {
                break;
            };
            if tx.blocking_send(request).is_err() {
                break;
            }
        }
    });
    let mut until = None;
    let mut viewer = Viewer::default();
    loop {
        tokio::select! {
            request=requests.recv()=>{
                match request {
                    None => return Ok(()),
                    Some(Request::Audio(ms)) => {
                        sound.0.lock().map_err(|_|"Audio failed")?.start(ms);
                        until=Some(tokio::time::Instant::now()+Duration::from_millis(ms.into()));
                    }
                    Some(Request::Begin) => { viewer.begin(); reply("ok")?; }
                    Some(Request::End) => { viewer.end(); reply("ok")?; }
                    Some(Request::Frame) => viewer.frame(&image)?,
                    Some(Request::Click(x, y)) => {
                        if let Some(events) = viewer.click(&image, x, y) {
                            let output = stage.process_fastpath_input(&mut image, &events)
                                .map_err(|_| "Viewer input failed")?;
                            for item in output {
                                if let ActiveStageOutput::ResponseFrame(data) = item {
                                    socket.write_all(&data).await.map_err(|_|"RDP write failed")?;
                                }
                            }
                            reply("ok")?;
                        } else {
                            reply("changed")?;
                        }
                    }
                }
            }
            _=async {if let Some(at)=until {tokio::time::sleep_until(at).await}}, if until.is_some()=>{
                let bytes=sound.0.lock().map_err(|_|"Audio failed")?.finish();
                until=None;
                match bytes {
                    Some(b) => reply(&B64.encode(b))?,
                    None => reply(sound.no_samples(stage.get_dvc::<RdpsndDvc>().is_some()))?,
                }
            }
            packet=socket.read_pdu()=>{
                let (action,body)=packet.map_err(|_|"RDP connection ended")?;
                let frames=stage.process(&mut image,action,&body,None).map_err(|_|"RDP session failed")?;
                for frame in frames {
                    match frame {
                        ActiveStageOutput::ResponseFrame(data)=>socket.write_all(&data).await.map_err(|_|"RDP write failed")?,
                        ActiveStageOutput::GraphicsUpdate(_) => viewer.changed(),
                        ActiveStageOutput::Terminate(_)=>return Ok(()),
                        ActiveStageOutput::DeactivateAll=>{
                            viewer.changed();
                            let mut activation=connection.activation_factory.create();
                            let mut buf=WriteBuf::new();
                            while !activation.connection_activation_state().is_terminal() {
                                single_sequence_step(&mut socket,&mut activation,&mut buf).await.map_err(|_|"Desktop change failed")?;
                            }
                            let ConnectionActivationState::Finalized {share_id,static_channel_chunk_size,..}
                                =activation.connection_activation_state() else { return Err("Unexpected desktop change") };
                            if !stage.reactivate(io,user,share_id,false,false,static_channel_chunk_size){
                                return Err("Invalid channel size");
                            }
                        }
                        _=>()
                    }
                }
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_registers_both_channels_without_sharing_devices() {
        let start = Start {
            slot: 1,
            user: "test".into(),
            domain: String::new(),
            client: "Desk1-test".into(),
            key: String::new(),
        };
        let local = ([127, 0, 0, 1], 0).into();
        let worker = std::env::current_exe().unwrap();
        let mut client = connector(&start, local, &worker, Sound::default()).unwrap();
        assert!(client.config.enable_audio_playback);
        assert!(!client.config.enable_audio_capture);
        client.get_static_channel_processor::<Rdpsnd>().unwrap();
        let dynamic = client
            .get_static_channel_processor::<DrdynvcClient>()
            .unwrap();
        assert!(dynamic.has_registered_dvc::<RdpsndDvc>());
        assert!(dynamic.get_dvc::<RdpsndDvc>().is_none());
        let devices = client.get_static_channel_processor::<Rdpdr>().unwrap();
        assert!(devices.downcast_backend::<NoopRdpdrBackend>().is_some());
        assert!(!devices.drive_hotplug_available());
    }
}
