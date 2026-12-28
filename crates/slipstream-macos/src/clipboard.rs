use super::MacOsBackend;
use slipstream_core::{PlatformBackend, PlatformError};

impl MacOsBackend {
    #[cfg(all(target_os = "macos", not(test)))]
    fn can_collect_copy(&self) -> bool {
        use std::sync::atomic::Ordering;

        self.live_injection_enabled
            && !self.is_hermetic_test_mode()
            && self.escape_key_sampler.is_none()
            && !self.simulate_pointer_for_test.load(Ordering::SeqCst)
            && !self.simulates_focus_on_activate_for_test()
            && !self.clipboard_fail_for_test.load(Ordering::SeqCst)
            && !self.secure_input_active()
    }

    // Only a changed generation is observed. Never save or restore another
    // owner's data, including after cancellation or failed delivery.
    pub(super) fn paste_generation(&self) -> Option<i64> {
        #[cfg(all(target_os = "macos", not(test)))]
        if self.can_collect_copy() {
            return live::paste_generation();
        }
        None
    }

    pub(super) fn stage_paste(
        &self,
        text: &str,
        prior: Option<i64>,
        check: &impl Fn() -> Result<(), PlatformError>,
    ) -> Result<i64, PlatformError> {
        if text.is_empty() || text.len() > slipstream_compat::dsl::MAX_INPUT_UTF8_BYTES {
            return Err(PlatformError::Backend(
                "Expected 1 to 8,192 UTF-8 bytes for this paste.".into(),
            ));
        }
        check()?;
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(expected) = prior {
            let active = || self.can_collect_copy() && check().is_ok();
            let result = live::stage_paste(expected, text, &active);
            check()?;
            if let Some(count) = result
                && expected.checked_add(1) == Some(count)
            {
                return Ok(count);
            }
        }
        #[cfg(not(all(target_os = "macos", not(test))))]
        let _ = prior;
        Err(PlatformError::Backend(
            "Clipboard changed or could not be prepared. No paste shortcut was sent.".into(),
        ))
    }

    pub async fn write_clipboard_text(&self, text: &str) -> Result<(), PlatformError> {
        let epoch = self.current_cancel_epoch();
        self.stage_paste(text, self.paste_generation(), &|| {
            if epoch != self.current_cancel_epoch() {
                return Err(self.cancel_error());
            }
            Ok(())
        })
        .map(|_| ())
    }

    /// Metadata only. A changed count establishes freshness, not the writer's identity.
    pub async fn clipboard_generation(&self) -> Option<i64> {
        #[cfg(all(target_os = "macos", not(test)))]
        if self.can_collect_copy() {
            return live::generation().await;
        }
        None
    }

    /// One explicit collection. The caller must still require exact equality
    /// before storing anything. No live access on the portable or test path.
    pub async fn copy_contents(
        self: std::sync::Arc<Self>,
        generation: i64,
        owner: super::BoundProcessIdentity,
        epoch: u64,
        expires: std::time::Instant,
        fence: std::sync::Arc<dyn super::ActuationFence>,
    ) -> Option<(String, String)> {
        #[cfg(all(target_os = "macos", not(test)))]
        {
            let backend = self.clone();
            let active = move || {
                fence.check_active().is_ok()
                    && self.current_cancel_epoch() == epoch
                    && self.can_collect_copy()
                    && Self::query_pid_start_ticks(owner.pid) == owner.start_time_ticks
                    && std::time::Instant::now() < expires
            };
            if generation < 0 || owner.pid == 0 || owner.start_time_ticks == 0 || !active() {
                return None;
            }
            live::read(generation, active, owner, backend).await
        }
        #[cfg(not(all(target_os = "macos", not(test))))]
        {
            let _ = (generation, owner, epoch, expires, fence);
            None
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
mod live {
    use std::time::{Duration, Instant};
    use tokio::sync::Semaphore;

    // A delayed pasteboard provider can outlive our timeout. Keep the slot
    // until the native call actually returns. Don't enqueue a second read.
    static READER: Semaphore = Semaphore::const_new(1);
    const MAX_BYTES: usize = 65_536;

    unsafe extern "C" {
        fn slipstream_paste_generation() -> i64;
        fn slipstream_stage_paste(
            expected: i64,
            input: *const u8,
            length: usize,
            active: unsafe extern "C" fn(*const std::ffi::c_void) -> u8,
            context: *const std::ffi::c_void,
        ) -> i64;
        fn slipstream_clipboard_generation() -> i64;
        fn slipstream_copied_text(
            expected: i64,
            output: *mut u8,
            capacity: usize,
            active: unsafe extern "C" fn(*const std::ffi::c_void) -> u8,
            context: *const std::ffi::c_void,
        ) -> usize;
    }

    pub(super) fn paste_generation() -> Option<i64> {
        // SAFETY: this is a count-only query with no pointers or data provider.
        let count = unsafe { slipstream_paste_generation() };
        (count >= 0).then_some(count)
    }

    pub(super) fn stage_paste(expected: i64, text: &str, active: &dyn Fn() -> bool) -> Option<i64> {
        // SAFETY: the bridge borrows the bytes and callback for this synchronous
        // call only. The string is copied before AppKit receives it.
        let count = unsafe {
            slipstream_stage_paste(
                expected,
                text.as_ptr(),
                text.len(),
                still_current,
                (&raw const active).cast(),
            )
        };
        (count >= 0).then_some(count)
    }

    async fn query<T: Send + 'static>(
        budget: Duration,
        read: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let permit = READER.try_acquire().ok()?;
        let deadline = Instant::now() + budget;
        // A delayed AppKit provider must not hold up runtime shutdown.
        let (send, recv) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .spawn(move || {
                if send.is_closed() || Instant::now() >= deadline {
                    return;
                }
                let result = read();
                drop(permit);
                if Instant::now() < deadline {
                    let _ = send.send(result);
                }
            })
            .ok()?;
        tokio::time::timeout_at(deadline.into(), recv)
            .await
            .ok()?
            .ok()?
    }

    pub(super) async fn generation() -> Option<i64> {
        query(Duration::from_millis(100), || {
            // SAFETY: the native bridge returns only a count or a negative sentinel.
            let count = unsafe { slipstream_clipboard_generation() };
            (count >= 0).then_some(count)
        })
        .await
    }

    pub(super) async fn read(
        generation: i64,
        active: impl Fn() -> bool + Send + 'static,
        owner: super::super::BoundProcessIdentity,
        backend: std::sync::Arc<super::MacOsBackend>,
    ) -> Option<(String, String)> {
        query(Duration::from_millis(400), move || {
            if !active() {
                return None;
            }
            let selected = backend.selected_copy_text(&owner, &active)?;
            if selected.trim().is_empty() || selected.len() > MAX_BYTES || !active() {
                return None;
            }
            let mut bytes = vec![0u8; selected.len()];
            let guard: &dyn Fn() -> bool = &active;
            // SAFETY: the bridge borrows this stack reference and owned output
            // buffer synchronously on this thread. Neither pointer escapes.
            let len = unsafe {
                slipstream_copied_text(
                    generation,
                    bytes.as_mut_ptr(),
                    bytes.len(),
                    still_current,
                    (&raw const guard).cast(),
                )
            };
            if len != selected.len() || !active() {
                return None;
            }
            Some((selected, String::from_utf8(bytes).ok()?))
        })
        .await
    }

    unsafe extern "C" fn still_current(context: *const std::ffi::c_void) -> u8 {
        // SAFETY: context is valid until the synchronous C call returns.
        let guard = unsafe { *context.cast::<&dyn Fn() -> bool>() };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(guard)).unwrap_or(false) as u8
    }
}
