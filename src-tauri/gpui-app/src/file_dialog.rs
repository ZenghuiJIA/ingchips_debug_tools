use gpui::AsyncApp;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};
use std::thread;

struct StaOneshotState<R> {
    ready: bool,
    value: Option<R>,
    waker: Option<Waker>,
}

struct StaOneshotFuture<R> {
    state: Arc<Mutex<StaOneshotState<R>>>,
}

impl<R> Future for StaOneshotFuture<R> {
    type Output = Option<R>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.ready {
            Poll::Ready(guard.value.take())
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Spawn a brand-new dedicated OS thread (never scheduled on GPUI's Windows WinRT MTA thread pool)
/// so `rfd::FileDialog` can cleanly initialize COM in STA (`COINIT_APARTMENTTHREADED`) without
/// hitting `RPC_E_CHANGED_MODE (0x80010106)`.
pub fn spawn_sta_dialog<R, F>(f: F) -> Option<Receiver<Option<R>>>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<Option<R>>();
    thread::Builder::new()
        .name("ai-hil-sta-dialog".into())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(f)).ok();
            let _ = tx.send(outcome);
        })
        .ok()?;
    Some(rx)
}

/// Execute any blocking closure (including `rfd::FileDialog` + file I/O returning `R`) on a fresh
/// STA-capable OS thread and wake the awaiting GPUI task via `std::task::Waker` with zero timer
/// polling overhead. Returns `None` only if OS thread creation fails or the closure panics.
pub async fn spawn_sta_blocking<R, F>(_cx: &AsyncApp, f: F) -> Option<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let state = Arc::new(Mutex::new(StaOneshotState {
        ready: false,
        value: None,
        waker: None,
    }));
    let state_bg = Arc::clone(&state);

    thread::Builder::new()
        .name("ai-hil-sta-dialog".into())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(f)).ok();
            let waker = {
                let mut guard = state_bg.lock().unwrap_or_else(|e| e.into_inner());
                guard.value = outcome;
                guard.ready = true;
                guard.waker.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        })
        .ok()?;

    StaOneshotFuture { state }.await
}

/// Unified async file-dialog runner for GPUI views (fixes GitHub Issue #1 on Windows).
///
/// Runs `f` (e.g. `rfd::FileDialog::new()...pick_file()` / `.save_file()` plus associated file I/O)
/// on a dedicated fresh OS thread completely isolated from WinRT MTA worker threads, waking GPUI
/// immediately via `Waker` upon dialog completion while keeping UI rendering 60FPS responsive.
pub async fn run_sta_file_dialog<T, F>(cx: &AsyncApp, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> Option<T> + Send + 'static,
{
    spawn_sta_blocking(cx, f).await.flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[cfg(target_os = "windows")]
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *const core::ffi::c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn sta_dialog_thread_is_isolated_from_winrt_mta_caller_thread() {
        const COINIT_MULTITHREADED: u32 = 0x0;
        const COINIT_APARTMENTTHREADED: u32 = 0x2;
        const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

        // Simulate GPUI's Windows background executor thread pre-initialized as MTA:
        let mta_host = thread::spawn(move || unsafe {
            let hr_mta = CoInitializeEx(core::ptr::null(), COINIT_MULTITHREADED);
            assert!(
                hr_mta == 0 || hr_mta == 1,
                "Expected S_OK/S_FALSE for MTA init, got 0x{:08X}",
                hr_mta as u32
            );

            // Confirm direct STA initialization on an MTA thread fails with RPC_E_CHANGED_MODE
            // (exact root cause of GitHub Issue #1 where rfd::FileDialog silently returned None):
            let hr_direct_sta = CoInitializeEx(core::ptr::null(), COINIT_APARTMENTTHREADED);
            assert_eq!(hr_direct_sta, RPC_E_CHANGED_MODE);

            // Now invoke `spawn_sta_dialog` from this MTA thread and verify the fresh OS thread
            // cleanly enters STA (S_OK == 0) and returns the payload!
            let rx = spawn_sta_dialog(|| {
                let hr_sta = CoInitializeEx(core::ptr::null(), COINIT_APARTMENTTHREADED);
                if hr_sta == 0 || hr_sta == 1 {
                    CoUninitialize();
                }
                (hr_sta, "sta-ok")
            })
            .expect("spawn_sta_dialog must spawn OS thread");

            let out = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("STA thread result")
                .expect("no panic");
            CoUninitialize();
            out
        })
        .join()
        .unwrap();

        assert_eq!(mta_host.0, 0, "Fresh STA thread must return S_OK (0)");
        assert_eq!(mta_host.1, "sta-ok");
    }

    #[gpui::test]
    fn gpui_async_run_sta_file_dialog_returns_value_and_handles_cancel(
        cx: &mut gpui::TestAppContext,
    ) {
        let out_holder = Arc::new(Mutex::new(None));
        let cancel_holder = Arc::new(Mutex::new(Some(99usize)));

        let out_cl = Arc::clone(&out_holder);
        let cancel_cl = Arc::clone(&cancel_holder);

        cx.spawn(async move |cx| {
            let v = run_sta_file_dialog(&cx, || Some(String::from("board.hilproj.json"))).await;
            *out_cl.lock().unwrap() = v;

            let c: Option<usize> = run_sta_file_dialog(&cx, || None).await;
            *cancel_cl.lock().unwrap() = c;
        })
        .detach();

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if out_holder.lock().unwrap().is_some() && cancel_holder.lock().unwrap().is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            out_holder.lock().unwrap().as_deref(),
            Some("board.hilproj.json")
        );
        assert_eq!(*cancel_holder.lock().unwrap(), None);
    }
}
