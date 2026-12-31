//! Headless Sentravue service: runs the engine and the control pipe with no
//! window, so per-user client processes can share one engine and database.
//! See `sentravue_lib::service`.

fn main() {
    if let Err(e) = sentravue_lib::service::run_blocking() {
        eprintln!("sentravue-service failed to start: {e}");
        std::process::exit(1);
    }
}
