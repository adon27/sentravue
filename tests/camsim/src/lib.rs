//! Camera simulator for Sentravue.
//!
//! Provides repeatable, hardware-free test infrastructure:
//! - an RTSP server streaming a real H.264 elementary stream over RTP,
//! - an ONVIF device service (Device, Media, PTZ),
//! - controls to inject failures (authentication, disconnects, stalls).
//!
//! It validates protocol handling and application behaviour. It does not
//! replace validation against real cameras and recorders.

pub mod h264;
pub mod onvif;
pub mod rtsp;

use std::sync::Arc;

pub struct Simulator {
    pub rtsp_port: u16,
    pub onvif_port: u16,
    pub rtsp: Arc<rtsp::Controls>,
    pub onvif: Arc<onvif::OnvifState>,
}

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub bind: String,
    pub rtsp_port: u16,
    pub onvif_port: u16,
    pub channels: u32,
    pub fps: u32,
    pub gop: u32,
    /// ONVIF user (always required) and, when `rtsp_auth` is set, RTSP too.
    pub username: String,
    pub password: String,
    pub rtsp_auth: bool,
    pub ptz_channels: Vec<u32>,
    pub advertised_host: String,
    pub clock_skew_secs: i64,
    /// Folder with `.ppm` photos shown instead of the colour bars, one per
    /// channel in file-name order, repeated.
    pub photos_dir: Option<std::path::PathBuf>,
}

impl Default for SimConfig {
    fn default() -> Self {
        SimConfig {
            bind: "127.0.0.1".into(),
            rtsp_port: 0,
            onvif_port: 0,
            channels: 4,
            fps: 10,
            gop: 10,
            username: "admin".into(),
            password: "simulator-pass-1".into(),
            rtsp_auth: true,
            ptz_channels: vec![1],
            advertised_host: "127.0.0.1".into(),
            clock_skew_secs: 0,
            photos_dir: None,
        }
    }
}

/// Loads every `.ppm` photo of a folder, in file-name order.
fn load_photos(dir: &std::path::Path) -> std::io::Result<Vec<h264::Photo>> {
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ppm")))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            h264::Photo::from_ppm(&std::fs::read(p)?).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: not a P6 PPM", p.display()))
            })
        })
        .collect()
}

pub async fn start(config: SimConfig) -> std::io::Result<Simulator> {
    let photos = match &config.photos_dir {
        Some(dir) => Arc::new(load_photos(dir)?),
        None => Arc::default(),
    };
    let rtsp = rtsp::start(
        &config.bind,
        config.rtsp_port,
        rtsp::RtspConfig { channels: config.channels, fps: config.fps, gop: config.gop, photos },
    )
    .await?;
    if config.rtsp_auth {
        rtsp.controls.set_credentials(Some((&config.username, &config.password)));
    }
    let onvif = onvif::start(
        &config.bind,
        config.onvif_port,
        onvif::OnvifConfig {
            channels: config.channels,
            rtsp_port: rtsp.port,
            username: config.username.clone(),
            password: config.password.clone(),
            ptz_channels: config.ptz_channels.clone(),
            advertised_host: config.advertised_host.clone(),
            clock_skew_secs: config.clock_skew_secs,
        },
    )
    .await?;
    Ok(Simulator { rtsp_port: rtsp.port, onvif_port: onvif.port, rtsp: rtsp.controls, onvif: onvif.state })
}
