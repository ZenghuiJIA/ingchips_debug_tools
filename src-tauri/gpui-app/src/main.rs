#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ai_hil_debugger_gpui::app::MainApp;
use gpui::{
    px, size, AppContext as _, Application, AssetSource, Bounds, Result, SharedString,
    TitlebarOptions, WindowBounds, WindowOptions,
};
use gpui_component::Root;
use hil_desktop_core::{AppConfig, DesktopBackend};
use std::borrow::Cow;

static BRAND_LOGO_PNG: &[u8] = include_bytes!("../assets/logo.png");

struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "brand/logo.png" {
            return Ok(Some(Cow::Borrowed(BRAND_LOGO_PNG)));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_component_assets::Assets.list(path)
    }
}

fn main() {
    let backend = DesktopBackend::new();
    let backend_for_window = backend.clone();

    Application::new()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_component::init(cx);

            let cfg = AppConfig::load();
            let win_w = cfg.window_width.clamp(960.0, 2560.0);
            let win_h = cfg.window_height.clamp(640.0, 1600.0);
            let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("AI-HIL Debugger — 嵌入式硬件在环调试系统".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            cx.open_window(options, move |window, cx| {
                let main_view = cx.new(|cx| MainApp::new(backend_for_window.clone(), window, cx));
                cx.new(|cx| Root::new(main_view, window, cx))
            })
            .expect("Failed to open AI-HIL GPUI window");
        });

    backend.shutdown();
}
