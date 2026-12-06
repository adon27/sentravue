//! Command-line camera simulator.
//!
//! ```text
//! camsim [--channels N] [--rtsp-port P] [--onvif-port P] [--fps N]
//!        [--user NAME] [--pass PASSWORD] [--no-rtsp-auth] [--photos DIR] [--bind ADDR]
//! ```

use camsim::SimConfig;

fn usage() -> ! {
    eprintln!(
        "camsim - Sentravue camera simulator\n\n\
         Options:\n  --channels N      number of channels (default 4)\n  --rtsp-port P     RTSP port (default 8554)\n  \
         --onvif-port P    ONVIF HTTP port (default 8580)\n  --fps N           frames per second (default 10)\n  \
         --user NAME       user name (default admin)\n  --pass PASSWORD   password (default simulator-pass-1)\n  \
         --no-rtsp-auth    serve RTSP without authentication\n  --photos DIR      show the .ppm photos of DIR instead of colour bars\n  --bind ADDR       listen address (default 127.0.0.1)"
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut config = SimConfig { rtsp_port: 8554, onvif_port: 8580, ..SimConfig::default() };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--channels" => config.channels = value().parse().unwrap_or_else(|_| usage()),
            "--rtsp-port" => config.rtsp_port = value().parse().unwrap_or_else(|_| usage()),
            "--onvif-port" => config.onvif_port = value().parse().unwrap_or_else(|_| usage()),
            "--fps" => config.fps = value().parse().unwrap_or_else(|_| usage()),
            "--user" => config.username = value(),
            "--pass" => config.password = value(),
            "--bind" => config.bind = value(),
            "--no-rtsp-auth" => config.rtsp_auth = false,
            "--photos" => config.photos_dir = Some(value().into()),
            _ => usage(),
        }
    }
    if config.bind != "127.0.0.1" {
        config.advertised_host = config.bind.clone();
    }
    let sim = camsim::start(config.clone()).await?;
    println!("camsim running ({} channel(s), {} fps)", config.channels, config.fps);
    println!("  ONVIF : http://{}:{}/onvif/device_service", config.bind, sim.onvif_port);
    println!("  RTSP  : rtsp://{}:{}/ch<N>/main  and  /ch<N>/sub", config.bind, sim.rtsp_port);
    println!("  user  : {}   (password as given with --pass)", config.username);
    println!("Press Ctrl+C to stop.");
    tokio::signal::ctrl_c().await?;
    Ok(())
}
