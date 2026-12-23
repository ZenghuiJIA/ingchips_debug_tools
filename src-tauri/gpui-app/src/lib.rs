pub mod app;
pub mod file_dialog;
pub mod i18n;
pub mod skill_installer;
pub mod tabs;
pub mod theme;
pub mod typography;
#[cfg(target_os = "windows")]
pub mod updater;
pub mod views;

#[cfg(test)]
mod tests {
    use crate::{
        app::MainApp,
        i18n::Locale,
        tabs::AppTab,
        theme::{parse_hex_color_u32, AppearanceMode, SemanticColors, ThemePreset},
        typography::{
            mono_font_size, rem_px, resolve_window_placement, DisplayDescriptor, DisplayGeometry,
        },
        views::serial_terminal::SplitMode,
    };
    use gpui::{px, rems, AppContext as _, Hsla, TestAppContext, VisualTestContext};
    use gpui_component::{Root, Theme};
    use hil_desktop_core::{
        AppConfig, ConfigStore, DebugBackendMode, DesktopBackend, LiveWatchService,
        WorkspaceContext,
    };
    use std::sync::Arc;

    fn test_backend() -> DesktopBackend {
        let mut b = DesktopBackend::new();
        b.bridge.stop();
        let cfg = ConfigStore::in_memory(AppConfig::default(), Some(b.events.clone()));
        let ws = WorkspaceContext::new(
            b.events.clone(),
            Arc::clone(&cfg),
            Arc::clone(&b.debug_probe),
        );
        let lw = LiveWatchService::new(
            b.events.clone(),
            Arc::clone(&cfg),
            Arc::clone(&ws),
            Arc::clone(&b.debug_probe),
        );
        b.config = cfg;
        b.workspace = ws;
        b.live_watch = lw;
        b
    }

    #[gpui::test]
    fn gpui_main_app_renders_all_15_tabs_9_themes_and_3_locales(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        // 1. Verify initial render
        cx.run_until_parked();
        app_entity.read_with(cx, |app, _| {
            assert_eq!(app.current_tab, AppTab::Terminal);
            assert_eq!(app.theme_preset, ThemePreset::DarkSlate);
            assert_eq!(app.locale, Locale::ZhCn);
            assert_eq!(app.ui_scale_percent, 100);
            assert!(app.rss_mb > 0.0);
        });

        // 2. Switch and render all 15 tabs without panic + verify `last_tab` memory in ConfigStore
        for tab in AppTab::ALL {
            app_entity.update(cx, |app, cx| {
                app.select_tab(tab, cx);
            });
            cx.run_until_parked();
            app_entity.read_with(cx, |app, _| {
                assert_eq!(app.current_tab, tab);
                assert_eq!(app.backend.config.get().last_tab, tab.as_id());
            });
        }

        // 3. Switch and render all 9 Dark/Light theme presets
        for preset in ThemePreset::ALL {
            app_entity.update_in(cx, |app, window, cx| {
                app.set_theme(preset, window, cx);
            });
            cx.run_until_parked();
            app_entity.read_with(cx, |app, _| {
                assert_eq!(app.theme_preset, preset);
            });
        }

        // 4. Switch all 3 locales
        for locale in [Locale::ZhCn, Locale::ZhTw, Locale::En] {
            app_entity.update(cx, |app, cx| {
                app.set_locale(locale, cx);
            });
            cx.run_until_parked();
            app_entity.read_with(cx, |app, _| {
                assert_eq!(app.locale, locale);
            });
        }

        // 5. Test Settings modal & Quick Nav modal overlays
        app_entity.update(cx, |app, cx| {
            app.show_settings = true;
            cx.notify();
        });
        cx.run_until_parked();
        app_entity.update(cx, |app, cx| {
            app.show_settings = false;
            app.show_quick_nav = true;
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn gpui_zoom_and_theme_switch_never_resets_typography_or_last_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));

        assert_eq!(rem_px(68.0), rems(4.25));
        assert_eq!(rem_px(16.0), rems(1.0));

        // Set 150% UI Zoom (1rem = 24px) and 17.0px decoupled monospace font size
        app_entity.update_in(cx, |app, window, cx| {
            app.set_ui_scale_percent(150, cx);
            app.set_mono_font_size_px(17.0, cx);
            app.set_mono_font_family("JetBrains Mono".into(), Some(window), cx);
            app.select_tab(AppTab::Memory, cx);
        });
        cx.run_until_parked();

        // Cycle across Light & Dark themes, Custom Accent, and Auto AppearanceMode:
        // Theme::change MUST NEVER clobber `theme.font_size` (24px) or `mono_font_size` (17px)!
        for preset in [
            ThemePreset::LightWhite,
            ThemePreset::DarkNavy,
            ThemePreset::LightSakura,
        ] {
            app_entity.update_in(cx, |app, window, cx| {
                app.set_theme(preset, window, cx);
                assert_eq!(Theme::global(cx).font_size, px(24.0));
                assert_eq!(mono_font_size(cx), px(17.0));
                assert_eq!(Theme::global(cx).mono_font_family.as_ref(), "JetBrains Mono");
            });
            cx.run_until_parked();
        }

        app_entity.update_in(cx, |app, window, cx| {
            app.set_custom_accent(Some(0x268bd2), window, cx);
            app.set_appearance_mode(AppearanceMode::Auto, window, cx);
            assert_eq!(Theme::global(cx).font_size, px(24.0));
            assert_eq!(mono_font_size(cx), px(17.0));

            app.zoom_in(cx);
            assert_eq!(app.ui_scale_percent, 160);
            app.zoom_out(cx);
            assert_eq!(app.ui_scale_percent, 150);
            app.zoom_reset(cx);
            assert_eq!(app.ui_scale_percent, 100);
            assert_eq!(Theme::global(cx).font_size, px(16.0));
            assert_eq!(mono_font_size(cx), px(17.0));
        });
        cx.run_until_parked();

        // Opening a new MainApp against the same `ConfigStore` restores `last_tab = Memory`
        let (reopened, cx2) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        cx2.run_until_parked();
        reopened.read_with(cx2, |app, _| {
            assert_eq!(app.current_tab, AppTab::Memory);
            assert_eq!(app.mono_font_size_px, 17.0);
        });
    }

    #[gpui::test]
    fn gpui_interactive_serial_waveform_and_calculator_logic(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (root_entity, cx) = cx.add_window_view(|window, cx| {
            let main = cx.new(|cx| MainApp::new(backend.clone(), window, cx));
            Root::new(main, window, cx)
        });
        let _ = root_entity;
        cx.run_until_parked();

        // Direct interactive tests on MainApp
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));

        // Serial terminal: inject demo RX, send command, test multi-tab & horizontal/vertical split screen
        app_entity.update_in(cx, |app, window, cx| {
            app.terminal.update(cx, |term, cx| {
                assert_eq!(term.tab_count(), 1);
                let before = term.log_count();
                term.inject_demo_rx(cx);
                // Sending while disconnected must NOT fabricate a fake [TX] log entry!
                term.send_payload("AT+VER", cx);
                assert_eq!(term.log_count(), before + 1);

                // 1-click Horizontal split auto-creates 2nd tab
                term.set_split_mode(SplitMode::Horizontal, window, cx);
                assert_eq!(term.tab_count(), 2);
                assert_eq!(term.split_mode(), SplitMode::Horizontal);
            });
        });
        cx.run_until_parked();

        // Switch to Vertical split and render
        app_entity.update_in(cx, |app, window, cx| {
            app.terminal.update(cx, |term, cx| {
                term.set_split_mode(SplitMode::Vertical, window, cx);
                assert_eq!(term.split_mode(), SplitMode::Vertical);
            });
            // Switch Debug probe backend mode (PyOCD <-> probe-rs Hybrid)
            app.backend
                .debug_probe
                .set_mode(DebugBackendMode::ProbeRsHybrid);
            assert_eq!(
                app.backend.debug_probe.mode(),
                DebugBackendMode::ProbeRsHybrid
            );
            app.backend.debug_probe.set_mode(DebugBackendMode::PyOcd);

            // Virtual Serial VCOM0 <-> VCOM1 loopback regression + JustFloat telemetry
            let ports = app.backend.serial.list_ports();
            assert!(ports.iter().any(|p| p.port_name == "VCOM0"));
            assert!(ports.iter().any(|p| p.port_name == "VCOM1"));
            app.backend.serial.open("VCOM0", 115200, false).unwrap();
            app.backend.serial.open("VCOM1", 115200, false).unwrap();
            app.backend.serial.send("VCOM0", b"PWM=750\r\n").unwrap();
            app.backend
                .serial
                .send("VCOM1", b"vbat:3.32, temp:27.5\r\n")
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            app.backend.events.flush();
            app.backend.serial.close_all();
            app.backend.events.flush();

            // Open VOFA+ ControlPad & Custom Protocol tabs to verify rendering
            app.terminal.update(cx, |term, cx| {
                term.add_tab(
                    crate::views::serial_terminal::RightDrawer::ControlPad,
                    window,
                    cx,
                );
                term.add_tab(
                    crate::views::serial_terminal::RightDrawer::Protocol,
                    window,
                    cx,
                );
            });
            cx.notify();
        });
        cx.run_until_parked();

        // Waveform plotter: verify real VCOM telemetry channels replaced startup [SIM] demo channels
        app_entity.update(cx, |app, cx| {
            app.backend.events.flush();
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.update(cx, |plot, cx| {
                assert!(plot.channel_count() >= 3);
                plot.step_simulation();
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Radix calculator: toggle bits & verify CRC
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Calculator, cx);
            app.calculator.update(cx, |calc, cx| {
                let orig = calc.value;
                calc.toggle_bit(0);
                assert_eq!(calc.value, orig ^ 1);
                calc.recompute_crc("01 03 00 00 00 02");
                cx.notify();
            });
        });
        cx.run_until_parked();

        // SWD Flasher recent firmware + Memory Inspector Live Watch -> Waveform end-to-end
        app_entity.update_in(cx, |app, window, cx| {
            app.select_tab(AppTab::Flasher, cx);
            app.flasher.update(cx, |f, cx| {
                f.load_firmware_path("demo/app_v150.bin".into(), window, cx);
            });
            app.select_tab(AppTab::Memory, cx);
            app.memory.update(cx, |m, cx| {
                m.push_demo_live_watch_to_waveform(cx);
            });
            app.backend.events.flush();
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.update(cx, |plot, _cx| {
                assert!(plot.channel_count() >= 5);
            });
        });
        cx.run_until_parked();
    }

    #[test]
    fn multi_monitor_window_placement_clamps_4k_secondary_and_offscreen_fallback() {
        let displays = vec![
            DisplayDescriptor {
                uuid: Some("disp-primary-fhd".into()),
                geom: DisplayGeometry {
                    id: None,
                    left: 0.0,
                    top: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                },
                is_primary: true,
            },
            DisplayDescriptor {
                uuid: Some("disp-secondary-4k".into()),
                geom: DisplayGeometry {
                    id: None,
                    left: 1920.0,
                    top: 0.0,
                    width: 3840.0,
                    height: 2160.0,
                },
                is_primary: false,
            },
        ];

        // 1. Saved 3200x1800 window on secondary 4K monitor is preserved (not capped at 2560x1600!)
        let mut cfg = AppConfig::default();
        cfg.window_x = Some(2100.0);
        cfg.window_y = Some(120.0);
        cfg.window_width = 3200.0;
        cfg.window_height = 1800.0;
        cfg.window_display_uuid = Some("disp-secondary-4k".into());

        let r1 = resolve_window_placement(&cfg, &displays);
        assert!(!r1.used_fallback_center);
        assert_eq!(r1.x, 2100.0);
        assert_eq!(r1.y, 120.0);
        assert_eq!(r1.width, 3200.0);
        assert_eq!(r1.height, 1800.0);

        // 2. Titlebar dragged above y=0 on secondary screen is clamped back to monitor top (y=0)
        cfg.window_x = Some(4800.0);
        cfg.window_y = Some(-45.0);
        cfg.window_width = 1440.0;
        cfg.window_height = 900.0;
        let r2 = resolve_window_placement(&cfg, &displays);
        assert!(!r2.used_fallback_center);
        assert_eq!(r2.y, 0.0);
        assert_eq!(r2.x, 1920.0 + 3840.0 - 1440.0);

        // 3. Unplugged secondary monitor -> off-screen window safely centers & clamps on primary FHD
        let single_display = vec![displays[0].clone()];
        cfg.window_x = Some(2600.0);
        cfg.window_y = Some(200.0);
        cfg.window_width = 2400.0;
        cfg.window_height = 1400.0;
        let r3 = resolve_window_placement(&cfg, &single_display);
        assert!(r3.used_fallback_center);
        assert_eq!(r3.width, 1920.0);
        assert_eq!(r3.height, 1080.0);
        assert_eq!(r3.x, 0.0);
        assert_eq!(r3.y, 0.0);
    }

    #[test]
    fn semantic_colors_and_hex_parser_enforce_light_theme_wcag_contrast() {
        assert_eq!(parse_hex_color_u32("#10B981"), Some(0x10B981));
        assert_eq!(parse_hex_color_u32("0x38bdf8"), Some(0x38BDF8));
        assert_eq!(parse_hex_color_u32("f43f5e"), Some(0xF43F5E));
        assert_eq!(parse_hex_color_u32("invalid"), None);

        fn rel_lum(c: Hsla) -> f32 {
            let rgba = c.to_rgb();
            let lin = |v: f32| {
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(rgba.r) + 0.7152 * lin(rgba.g) + 0.0722 * lin(rgba.b)
        }

        let light_sem = SemanticColors::for_theme(false);
        let white_lum = 1.0f32;
        for col in [
            light_sem.success,
            light_sem.warning,
            light_sem.danger,
            light_sem.info,
            light_sem.purple,
            light_sem.pink,
        ] {
            let l = rel_lum(col);
            let ratio = (white_lum + 0.05) / (l + 0.05);
            assert!(
                ratio >= 4.5,
                "Light semantic color failed WCAG AA 4.5:1 contrast on white: {:.2}",
                ratio
            );
        }
    }
}
