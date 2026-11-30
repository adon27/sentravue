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
        }
    }
}

pub async fn start(config: SimConfig) -> std::io::Result<Simulator> {
    let rtsp = rtsp::start(
        &config.bind,
        config.rtsp_port,
        rtsp::RtspConfig { channels: config.channels, fps: config.fps, gop: config.gop },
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
