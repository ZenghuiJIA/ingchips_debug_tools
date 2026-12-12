use gpui::{rgb, Hsla};
use gpui_component::IconName;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabCategory {
    Comm,
    Firmware,
    Swd,
    Tool,
}

impl TabCategory {
    pub const ALL: [TabCategory; 4] = [Self::Comm, Self::Firmware, Self::Swd, Self::Tool];

    pub fn title_key(self) -> &'static str {
        match self {
            Self::Comm => "cat_comm",
            Self::Firmware => "cat_firmware",
            Self::Swd => "cat_swd",
            Self::Tool => "cat_tool",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppTab {
    Terminal,
    Plotter,
    BleRf,
    Flasher,
    Merger,
    Analyzer,
    Svd,
    Rtos,
    Lcd,
    HardFault,
    Memory,
    Profiler,
    Sequencer,
    Calculator,
    Ai,
}

impl AppTab {
    pub const ALL: [AppTab; 15] = [
        Self::Terminal,
        Self::Plotter,
        Self::BleRf,
        Self::Flasher,
        Self::Merger,
        Self::Analyzer,
        Self::Svd,
        Self::Rtos,
        Self::Lcd,
        Self::HardFault,
        Self::Memory,
        Self::Profiler,
        Self::Sequencer,
        Self::Calculator,
        Self::Ai,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::Terminal)
    }

    pub fn title_key(self) -> &'static str {
        match self {
            Self::Terminal => "tab_terminal",
            Self::Plotter => "tab_plotter",
            Self::BleRf => "tab_ble_rf",
            Self::Flasher => "tab_flasher",
            Self::Merger => "tab_merger",
            Self::Analyzer => "tab_analyzer",
            Self::Svd => "tab_svd",
            Self::Rtos => "tab_rtos",
            Self::Lcd => "tab_lcd",
            Self::HardFault => "tab_hardfault",
            Self::Memory => "tab_memory",
            Self::Profiler => "tab_profiler",
            Self::Sequencer => "tab_sequencer",
            Self::Calculator => "tab_calculator",
            Self::Ai => "tab_ai",
        }
    }

    pub fn desc_key(self) -> &'static str {
        match self {
            Self::Terminal => "desc_terminal",
            Self::Plotter => "desc_plotter",
            Self::BleRf => "desc_ble_rf",
            Self::Flasher => "desc_flasher",
            Self::Merger => "desc_merger",
            Self::Analyzer => "desc_analyzer",
            Self::Svd => "desc_svd",
            Self::Rtos => "desc_rtos",
            Self::Lcd => "desc_lcd",
            Self::HardFault => "desc_hardfault",
            Self::Memory => "desc_memory",
            Self::Profiler => "desc_profiler",
            Self::Sequencer => "desc_sequencer",
            Self::Calculator => "desc_calculator",
            Self::Ai => "desc_ai",
        }
    }

    pub fn category(self) -> TabCategory {
        match self {
            Self::Terminal | Self::Plotter | Self::BleRf => TabCategory::Comm,
            Self::Flasher | Self::Merger | Self::Analyzer => TabCategory::Firmware,
            Self::Svd
            | Self::Rtos
            | Self::Lcd
            | Self::HardFault
            | Self::Memory
            | Self::Profiler => TabCategory::Swd,
            Self::Sequencer | Self::Calculator | Self::Ai => TabCategory::Tool,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Terminal => IconName::SquareTerminal,
            Self::Plotter => IconName::LayoutDashboard,
            Self::BleRf => IconName::Globe,
            Self::Flasher => IconName::ArrowUp,
            Self::Merger => IconName::GalleryVerticalEnd,
            Self::Analyzer => IconName::ChartPie,
            Self::Svd => IconName::Settings2,
            Self::Rtos => IconName::Inspector,
            Self::Lcd => IconName::Frame,
            Self::HardFault => IconName::TriangleAlert,
            Self::Memory => IconName::BookOpen,
            Self::Profiler => IconName::Map,
            Self::Sequencer => IconName::Redo2,
            Self::Calculator => IconName::ALargeSmall,
            Self::Ai => IconName::Bot,
        }
    }

    pub fn accent_color(self) -> Hsla {
        let hex = match self {
            Self::Terminal | Self::Merger | Self::Memory | Self::Calculator => 0x10b981,
            Self::Plotter | Self::Lcd => 0x06b6d4,
            Self::BleRf | Self::Sequencer => 0x3b82f6,
            Self::Flasher | Self::Profiler => 0xf59e0b,
            Self::Analyzer => 0x14b8a6,
            Self::Svd => 0x6366f1,
            Self::Rtos => 0xa855f7,
            Self::HardFault => 0xf43f5e,
            Self::Ai => 0xd946ef,
        };
        rgb(hex).into()
    }
}
