#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ai_hil_debugger_gpui::{
    app::{init_app_keys, MainApp},
    skill_installer::try_handle_cli_args,
    typography::{build_startup_window_options, register_bundled_fonts},
};
use gpui::{AppContext as _, Application, AssetSource, Result, SharedString};
use gpui_component::Root;
use hil_desktop_core::DesktopBackend;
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
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(exit_code) = try_handle_cli_args(&cli_args) {
        std::process::exit(exit_code);
    }

    let backend = DesktopBackend::new();
    let backend_for_window = backend.clone();

    Application::new()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            register_bundled_fonts(cx);
            init_app_keys(cx);

            let cfg = backend_for_window.config.get();
            let options = build_startup_window_options(&cfg, cx);

            cx.open_window(options, move |window, cx| {
                let main_view =
                    cx.new(|cx| MainApp::new(backend_for_window.clone(), window, cx));
                cx.new(|cx| Root::new(main_view, window, cx))
            })
            .expect("Failed to open AI-HIL GPUI window");
        });

    backend.shutdown();
}
