use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::time::sleep_until;

use crate::{Gateway, MacAddress, ProxyConfig, transaction_queue::Priority};

const SESSION_CHECK_INTERVAL: Duration = Duration::from_millis(250);

pub(super) struct PollSchedule {
    active: bool,
    hash: u64,
    next: Instant,
}

impl PollSchedule {
    pub(super) fn new(mac: MacAddress, config: &ProxyConfig) -> Self {
        let mut hash = DefaultHasher::new();
        mac.hash(&mut hash);
        let hash = hash.finish();
        Self {
            active: false,
            hash,
            next: Instant::now() + Self::phase(hash, config.idle_poll_interval),
        }
    }

    fn phase(hash: u64, period: Duration) -> Duration {
        Duration::from_millis(hash % (period.as_millis() as u64).max(1))
    }

    fn update(
        &mut self,
        now: Instant,
        active: bool,
        config: &ProxyConfig,
        backed_off_until: Option<Instant>,
    ) -> (bool, Instant) {
        let period = if active {
            config.active_poll_interval
        } else {
            config.idle_poll_interval
        };
        if self.active != active {
            self.active = active;
            self.next = now + Self::phase(self.hash, period);
        }
        // Keep the cadence separate from backoff so an explicit Scan can
        // restore polling before the backoff would otherwise expire.
        let due = backed_off_until.map_or(self.next, |until| self.next.max(until));
        if now < due {
            return (false, due);
        }
        self.next = now + period;
        (true, self.next)
    }
}

impl Gateway {
    /// Polls set-up Native Devices until the Gateway shuts down.
    pub async fn poll_native_devices(self: Arc<Self>) {
        loop {
            let mut guard = self.state.lock().await;
            let now = Instant::now();
            let mut next_wake = now + SESSION_CHECK_INTERVAL;
            let state = &mut *guard;
            let Some(proxies) = state.proxies.as_mut() else {
                return;
            };
            let due: Vec<_> = proxies
                .iter_mut()
                .filter_map(|(&mac, proxy)| {
                    let device = &state.devices[&mac];
                    if !self.adapters[device.adapter].adapter.capabilities().poll {
                        return None;
                    }
                    let active = proxy.has_sessions();
                    let (ready, next) = proxy.poll.update(
                        now,
                        active,
                        &self.proxy_config,
                        device.backed_off_until(),
                    );
                    next_wake = next_wake.min(next);
                    ready.then_some(mac)
                })
                .collect();
            for mac in due {
                let device = &state.devices[&mac];
                let adapter = &self.adapters[device.adapter].adapter;
                // Skip an overrun rather than queueing another cycle behind slow reads.
                if state.pending_reads.get(&mac).is_some_and(|reads| {
                    reads
                        .values()
                        .any(|read| matches!(read.priority, Priority::Poll(_)))
                }) {
                    continue;
                }
                let profile = device
                    .profile
                    .as_deref()
                    .expect("set-up Native Device has a Device Profile");
                let addresses = adapter.poll_set(profile);
                for address in addresses {
                    let _ = self.schedule_native_read(state, mac, &address, true);
                }
            }
            // Drop the Gateway lock before sleeping or waiting for the next poll.
            drop(guard);
            sleep_until(next_wake.into()).await;
        }
    }
}
