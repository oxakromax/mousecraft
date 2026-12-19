//! IPC request handler for the daemon.

use std::sync::{Arc, Mutex};

use mousecraft_ipc::{
    ConnectionId, DeviceInfo, ErrorCode, Event, IpcError, PROTOCOL_VERSION, RequestBody,
    RequestHandler, ResponseBody,
};

use crate::state::{CaptureError, DaemonHooks, Shared, clamp_capture_timeout};

pub struct DaemonHandler {
    shared: Arc<Shared>,
    hooks: Arc<Mutex<DaemonHooks>>,
    config_write: Mutex<()>,
}

impl DaemonHandler {
    pub fn new(shared: Arc<Shared>, hooks: Arc<Mutex<DaemonHooks>>) -> Self {
        DaemonHandler {
            shared,
            hooks,
            config_write: Mutex::new(()),
        }
    }
}

fn error(code: ErrorCode, message: impl Into<String>) -> IpcError {
    IpcError {
        code,
        message: message.into(),
    }
}

impl RequestHandler for DaemonHandler {
    fn handle(&self, conn: ConnectionId, body: RequestBody) -> Result<ResponseBody, IpcError> {
        match body {
            RequestBody::Hello { protocol } => {
                if protocol == PROTOCOL_VERSION {
                    Ok(ResponseBody::Hello {
                        protocol: PROTOCOL_VERSION,
                        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    })
                } else {
                    Err(error(
                        ErrorCode::Unsupported,
                        format!(
                            "unsupported protocol version {protocol} (expected {PROTOCOL_VERSION})"
                        ),
                    ))
                }
            }
            RequestBody::GetStatus => Ok(ResponseBody::Status(self.shared.status())),
            RequestBody::GetConfig => {
                let config = self
                    .shared
                    .engine
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .config()
                    .clone();
                Ok(ResponseBody::Config { config })
            }
            RequestBody::SetConfig { config } => {
                let _config_guard = self
                    .config_write
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Err(validation_error) = config.validate() {
                    return Err(error(
                        ErrorCode::InvalidConfig,
                        validation_error.to_string(),
                    ));
                }
                if let Err(save_error) = config.save(&self.shared.config_path) {
                    return Err(error(ErrorCode::Io, save_error.to_string()));
                }
                let control = self.shared.control();
                let now = self.shared.now();
                {
                    let mut hooks = self
                        .hooks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let releases = hooks.set_config(config, now);
                    if let Some(control) = &control {
                        control.inject(releases);
                    }
                }
                if let Some(control) = &control {
                    control.refresh_devices();
                }
                self.shared.clear_config_error();
                self.shared.publish(Event::ConfigChanged);
                Ok(ResponseBody::Ok)
            }
            RequestBody::SetPaused { paused } => {
                let control = self.shared.control();
                let now = self.shared.now();
                {
                    let mut hooks = self
                        .hooks
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let releases = hooks.set_paused(paused, now);
                    if let Some(control) = &control {
                        control.inject(releases);
                    }
                }
                if let Some(control) = &control {
                    control.wake();
                }
                let status = self.shared.status();
                self.shared.publish(Event::Status(status));
                Ok(ResponseBody::Ok)
            }
            RequestBody::ListDevices => {
                let (devices, grabbed) = match self.shared.control() {
                    Some(control) => (control.list_devices(), control.status().grabbed_devices),
                    None => (Vec::new(), Vec::new()),
                };
                let devices = devices
                    .into_iter()
                    // Keyboards, power buttons and audio jacks are of no use
                    // to clients.
                    .filter(|device| device.is_pointer)
                    .map(|device| {
                        let is_grabbed = grabbed
                            .iter()
                            .any(|name| name == &device.name || name == &device.path);
                        DeviceInfo {
                            name: device.name,
                            path: device.path,
                            vendor_id: device.vendor_id,
                            product_id: device.product_id,
                            grabbed: is_grabbed,
                        }
                    })
                    .collect();
                Ok(ResponseBody::Devices { devices })
            }
            RequestBody::RecentApps => Ok(ResponseBody::RecentApps {
                apps: self.shared.recent_apps(),
            }),
            RequestBody::CaptureButton { timeout_ms } => {
                let timeout_ms = clamp_capture_timeout(timeout_ms);
                match self.shared.capture_button(conn, timeout_ms) {
                    Ok(button) => Ok(ResponseBody::Captured { button }),
                    Err(CaptureError::Busy) => Err(error(
                        ErrorCode::Busy,
                        "another button capture is already in progress",
                    )),
                }
            }
            RequestBody::Subscribe => Ok(ResponseBody::Ok),
        }
    }

    fn disconnected(&self, conn: ConnectionId) {
        if self.shared.capture.connection_closed(conn) {
            log::debug!("cancelled CaptureButton wait for closed IPC connection {conn:?}");
        }
    }
}

#[cfg(test)]
mod tests;
