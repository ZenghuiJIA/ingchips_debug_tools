//! SWD debugging suite facade (`views/swd/*`).
//! Re-exports all 6 SWD views with 100% external signature compatibility for `views/mod.rs` and `app.rs`.

#[path = "swd/common.rs"]
mod common;
#[path = "swd/hardfault.rs"]
pub mod hardfault;
#[path = "swd/lcd_mirror.rs"]
pub mod lcd_mirror;
#[path = "swd/live_watch.rs"]
pub mod live_watch;
#[path = "swd/mcu_profiler.rs"]
pub mod mcu_profiler;
#[path = "swd/memory_inspector.rs"]
pub mod memory_inspector;
#[path = "swd/rtos_tracer.rs"]
pub mod rtos_tracer;
#[path = "swd/svd_inspector.rs"]
pub mod svd_inspector;

pub use hardfault::HardFaultInspectorView;
pub use lcd_mirror::LcdScreenMirrorView;
pub use live_watch::LiveWatchEntry;
pub use mcu_profiler::McuProfilerView;
pub use memory_inspector::MemoryInspectorView;
pub use rtos_tracer::RTOSTracerView;
pub use svd_inspector::SvdRegisterInspectorView;
