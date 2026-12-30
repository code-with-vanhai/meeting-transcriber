//! Endpoint notifications: selected device removal and default-route changes.
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};

use windows::{
    core::{implement, Result, PCWSTR},
    Win32::{
        Foundation::PROPERTYKEY,
        Media::Audio::*,
        System::Com::{IAgileObject, IAgileObject_Impl},
    },
};

pub(super) const DEFAULT_CHANGED: u8 = 1;
pub(super) const GONE: u8 = 2;

/// Bit masks of default roles the captured endpoint holds: `1` console, `2` communications.
pub(super) const CONSOLE: u8 = 1;
pub(super) const COMMUNICATIONS: u8 = 2;

/// Flags written by COM callbacks and polled by the capture thread.
pub(super) struct Shared {
    pub state: AtomicU8,
    pub id: String,
    pub roles: u8,
    pub flow: EDataFlow,
}

impl Shared {
    /// The source loss recorded by callbacks, if any.
    pub(super) fn lost(&self) -> std::io::Result<()> {
        match self.state.load(Ordering::Relaxed) {
            DEFAULT_CHANGED => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "the default audio device changed during capture",
            )),
            GONE => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "the selected audio device was removed or disabled",
            )),
            _ => Ok(()),
        }
    }
}

#[implement(IMMNotificationClient, IAgileObject)]
struct Client(Arc<Shared>);

impl IAgileObject_Impl for Client_Impl {}

fn same(text: PCWSTR, id: &str) -> bool {
    if text.is_null() {
        return false;
    }
    // SAFETY: MMDevice API passes a NUL-terminated device identifier valid for the call.
    unsafe { text.to_string() }.is_ok_and(|value| value == id)
}

impl Client_Impl {
    fn flag(&self, trigger: bool, value: u8) -> Result<()> {
        if trigger {
            let _ = self
                .0
                .state
                .compare_exchange(0, value, Ordering::Relaxed, Ordering::Relaxed);
        }
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Client_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> Result<()> {
        self.flag(same(*id, &self.0.id) && state != DEVICE_STATE_ACTIVE, GONE)
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> Result<()> {
        self.flag(same(*id, &self.0.id), GONE)
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> Result<()> {
        let role = if role == eConsole {
            CONSOLE
        } else if role == eCommunications {
            COMMUNICATIONS
        } else {
            0
        };
        self.flag(
            flow == self.0.flow && self.0.roles & role != 0 && !same(*id, &self.0.id),
            DEFAULT_CHANGED,
        )
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// A registered notification client; Drop unregisters within the registering apartment.
pub(super) struct Registered {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Registered {
    pub(super) fn new(enumerator: &IMMDeviceEnumerator, shared: Arc<Shared>) -> Result<Self> {
        let client: IMMNotificationClient = Client(shared).into();
        // SAFETY: COM is initialized on this thread; the agile client outlives the registration.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }?;
        Ok(Self {
            enumerator: enumerator.clone(),
            client,
        })
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: Same thread and apartment as the registration; the client is still alive.
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}
