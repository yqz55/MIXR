//! Each extra tab owns a lease for one output. Never start a default capture
//! while waiting for the host to choose that output.
use super::*;
use anyhow::{Result, ensure};
use mixr_display::{ExtendRequest, ExtensionGrant};
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) type Request = Receiver<Result<Reservation>>;

// A tab can be closed while the host is still creating its display. If the
// receiver vanishes, release the unused lease even if the reply was queued.
pub(super) struct Reservation {
    runtime: Runtime,
    device: Device,
    grant: Option<ExtensionGrant>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(grant) = self.grant.take() {
            let runtime = self.runtime.clone();
            let device = self.device.clone();
            std::thread::spawn(move || {
                let _ = runtime.request(&device, "super-end", Some(grant.token));
            });
        }
    }
}

impl Tab {
    pub(super) fn connecting(&self) -> bool {
        self.creating.is_some() || self.session.is_some()
    }

    pub(super) fn extra(
        s: &Store,
        source: &Self,
        number: usize,
        device: Device,
        size: Vec2,
    ) -> Self {
        let mut tab = Tab::idle(s, device);
        tab.number = number;
        tab.extension = true;
        tab.multiple = true;
        tab.size = size;
        let scale = source.screen_scale().map(|scale| scale.current);
        if s.preview {
            tab.display = Some(number as i32 - 1);
            tab.preview_extension(scale);
            return tab;
        }

        if !source
            .session
            .as_ref()
            .is_some_and(|s| s.supports_display_tabs())
        {
            tab.message = "请先更新被控端 MIXR 以支持多显示器。".into();
            return tab;
        }
        let Some(runtime) = s.runtime.clone() else {
            tab.message = "服务尚未启动".into();
            return tab;
        };
        let device = tab.device.clone();
        let query = source
            .ticket
            .clone()
            .or_else(|| source.display.map(|i| format!("display:{i}")));
        let (tx, rx) = mpsc::channel();
        tab.creating = Some(rx);
        std::thread::spawn(move || {
            let request = || -> Result<Reservation> {
                // The user need not open Display settings before pressing +.
                let scale = scale.or_else(|| {
                    let reply = runtime
                        .request(&device, "super-choices", Some(query.unwrap_or_default()))
                        .ok()?;
                    let offer: QuickOffer = serde_json::from_str(&reply).ok()?;
                    offer.resolutions().ok()?;
                    Some(offer.windows_scale?.current)
                });
                let options = ExtendRequest {
                    occupied: Vec::new(), // The host fills this from authenticated, live captures.
                    resolution: format!("{}x{}", size.x as u32, size.y as u32),
                    scale,
                };
                let body = runtime.request(
                    &device,
                    "super-extend",
                    Some(serde_json::to_string(&options)?),
                )?;
                let grant: ExtensionGrant = serde_json::from_str(&body)?;
                ensure!(
                    grant.token.len() == 44 && grant.index < 128,
                    "无效的扩展显示器授权"
                );
                grant.plan.size()?;
                Ok(Reservation {
                    runtime,
                    device,
                    grant: Some(grant),
                })
            };
            let _ = tx.send(request());
        });
        tab
    }

    pub(super) fn poll_extension(&mut self) {
        let Some(receiver) = &self.creating else {
            return;
        };
        let result = match receiver.try_recv() {
            Err(TryRecvError::Empty) if self.started.elapsed() < Duration::from_secs(40) => return,
            Err(_) => Err(anyhow::anyhow!("等待被控端分配显示器超时，请重试。")),
            Ok(result) => result,
        };
        self.creating = None;
        match result {
            Ok(mut reservation) => {
                let grant = reservation.grant.take().unwrap();
                self.session = Some(Rc::new(
                    reservation
                        .runtime
                        .connect_extension(self.device.clone(), grant.token.clone()),
                ));
                self.ticket = Some(grant.token);
                self.plan = Some(grant.plan);
                self.display = Some(grant.index as i32);
                self.started = Instant::now();
                self.renewal = self.started;
            }
            Err(error) => self.message = error.to_string(),
        }
    }
}
