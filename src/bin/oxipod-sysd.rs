use oxipod_core::{IpcServer, SocketKind, init_logging};
use oxipod_sys::SysService;
use std::process::ExitCode;
use tracing::{error, info, warn};

fn main() -> ExitCode {
    init_logging("oxipod_sys=info,oxipod_sysd=info");

    let server = match IpcServer::bind(SocketKind::Sys) {
        Ok(server) => server,
        Err(err) => {
            error!("failed to bind sys.sock: {err}");
            return ExitCode::FAILURE;
        }
    };

    info!("oxipod-sysd listening on {}", server.path().display());
    let service = SysService::linux_default();

    loop {
        if let Err(err) = server.handle_next(|req| service.handle_request(req)) {
            warn!("IPC request error on sys.sock: {err}");
        }
    }
}
