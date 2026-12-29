//! Cross-thread UI event queue for `AppController`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::IShellItem;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::AgileReference;

pub(crate) const WM_APP_EVENT: u32 = WM_APP + 3;

/// High-level UI events routed to `AppController`.
pub(crate) enum AppEvent {
    AddressBarNavigated(AgileReference<IShellItem>),
    ShellBrowserNavigated(AgileReference<IShellItem>),
    ShellBrowserNavigationFailed,
}

/// Lightweight thread-safe event queue that wakes the host window via `PostMessageW`.
#[derive(Clone)]
pub(crate) struct EventQueue {
    hwnd: usize,
    queue: Arc<Mutex<VecDeque<AppEvent>>>,
}

impl EventQueue {
    pub(crate) fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd.0 as usize,
            queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub(crate) fn push(&self, event: AppEvent) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_APP_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub(crate) fn pop(&self) -> Option<AppEvent> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}
