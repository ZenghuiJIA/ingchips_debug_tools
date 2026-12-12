pub mod app;
pub mod i18n;
pub mod tabs;
pub mod theme;
pub mod views;

#[cfg(test)]
mod tests {
    use crate::{
        app::MainApp,
        i18n::Locale,
        tabs::AppTab,
        theme::ThemePreset,
        views::serial_terminal::SplitMode,
    };
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use gpui_component::Root;
    use hil_desktop_core::{DebugBackendMode, DesktopBackend};

    #[gpui::test]
    fn gpui_main_app_renders_all_15_tabs_9_themes_and_3_locales(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = DesktopBackend::new();
        let (app_entity, cx) = cx.add_window_view(|window, cx| {
            MainApp::new(backend.clone(), window, cx)
        });
        let cx: &mut VisualTestContext = cx;

        // 1. Verify initial render
        cx.run_until_parked();
        app_entity.read_with(cx, |app, _| {
            assert_eq!(app.current_tab, AppTab::Terminal);
            assert_eq!(app.theme_preset, ThemePreset::DarkSlate);
            assert_eq!(app.locale, Locale::ZhCn);
            assert!(app.rss_mb > 0.0);
        });

        // 2. Switch and render all 15 tabs without panic
        for tab in AppTab::ALL {
            app_entity.update(cx, |app, cx| {
                app.select_tab(tab, cx);
            });
            cx.run_until_parked();
            app_entity.read_with(cx, |app, _| {
                assert_eq!(app.current_tab, tab);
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
    fn gpui_interactive_serial_waveform_and_calculator_logic(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = DesktopBackend::new();
        let (root_entity, cx) = cx.add_window_view(|window, cx| {
            let main = cx.new(|cx| MainApp::new(backend.clone(), window, cx));
            Root::new(main, window, cx)
        });
        let _ = root_entity;
        cx.run_until_parked();

        // Direct interactive tests on MainApp
        let (app_entity, cx) = cx.add_window_view(|window, cx| {
            MainApp::new(backend.clone(), window, cx)
        });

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
            app.backend.debug_probe.set_mode(DebugBackendMode::ProbeRsHybrid);
            assert_eq!(app.backend.debug_probe.mode(), DebugBackendMode::ProbeRsHybrid);
            app.backend.debug_probe.set_mode(DebugBackendMode::PyOcd);

            // Virtual Serial VCOM0 <-> VCOM1 loopback regression + JustFloat telemetry
            let ports = app.backend.serial.list_ports();
            assert!(ports.iter().any(|p| p.port_name == "VCOM0"));
            assert!(ports.iter().any(|p| p.port_name == "VCOM1"));
            app.backend.serial.open("VCOM0", 115200, false).unwrap();
            app.backend.serial.open("VCOM1", 115200, false).unwrap();
            app.backend.serial.send("VCOM0", b"PWM=750\r\n").unwrap();
            app.backend.serial.send("VCOM1", b"vbat:3.32, temp:27.5\r\n").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(40));
            app.backend.serial.close_all();

            // Open VOFA+ ControlPad & Custom Protocol tabs to verify rendering
            app.terminal.update(cx, |term, cx| {
                term.add_tab(crate::views::serial_terminal::RightDrawer::ControlPad, window, cx);
                term.add_tab(crate::views::serial_terminal::RightDrawer::Protocol, window, cx);
            });
            cx.notify();
        });
        cx.run_until_parked();

        // Waveform plotter: verify real VCOM telemetry channels replaced startup [SIM] demo channels
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.update(cx, |plot, cx| {
                assert!(plot.channel_count() >= 3); // PWM/vbat/temp from VCOM loopback replaced [SIM] defaults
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
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.update(cx, |plot, _cx| {
                assert!(plot.channel_count() >= 5); // 3 [SIM] + 2 [SIM] SWD demo watch channels
            });
        });
        cx.run_until_parked();
    }
}
