//! HIL test sequencer & Dual-Mode AI Copilot / MCP console facade (`views/automation/*`).
//! Re-exports `HilTestSequencerView` and `AiCopilotView` with 100% compatibility for `views/mod.rs` and `app.rs`.

#[path = "automation/hil_sequencer.rs"]
pub mod hil_sequencer;
#[path = "automation/mcp_copilot.rs"]
pub mod mcp_copilot;

pub use hil_sequencer::HilTestSequencerView;
pub use mcp_copilot::AiCopilotView;
