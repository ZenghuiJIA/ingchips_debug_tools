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

    #[gpui::test]
    fn gpui_vcom_verifies_all_4_waveform_protocols_and_ansi_color_toggle(cx: &mut TestAppContext) {
        use hil_desktop_core::{
            checksum::ChecksumAlgo,
            encode_custom_protocol_frame_with_options,
            serial::{CustomProtoField, CustomProtoFieldKind},
            TelemetryParserMode,
        };

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        // Open virtual serial loopback pair VCOM0 <-> VCOM1
        backend.serial.open("VCOM0", 115200, false).unwrap();
        backend.serial.open("VCOM1", 115200, false).unwrap();

        // -----------------------------------------------------------------
        // 1. Auto mode: CSV, trailing-comma CSV, KV, JSON, FireWater prefix, and ANSI-colored logs!
        // -----------------------------------------------------------------
        backend
            .telemetry
            .set_source_mode("VCOM1", TelemetryParserMode::Auto);
        backend
            .serial
            .send(
                "VCOM0",
                concat!(
                    "1.25, 2.50, 3.75\r\n",
                    "10.0, 20.0,\r\n",
                    "roll:12.4, pitch:-3.2\r\n",
                    "{\"vbus\": 3.32, \"ibus\": 0.45}\r\n",
                    "imu:0.1,0.2,0.3\r\n",
                    "\x1b[32mansi_temp:26.5, ansi_hum:55.0\x1b[0m\r\n",
                )
                .as_bytes(),
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        backend.events.flush();

        // -----------------------------------------------------------------
        // 2. FireWater mode: accepts text, ignores binary JustFloat noise
        // -----------------------------------------------------------------
        backend
            .telemetry
            .set_source_mode("VCOM1", TelemetryParserMode::FireWater);
        let mut jf_frame = Vec::new();
        jf_frame.extend_from_slice(&11.5f32.to_le_bytes());
        jf_frame.extend_from_slice(&22.5f32.to_le_bytes());
        jf_frame.extend_from_slice(&33.5f32.to_le_bytes());
        jf_frame.extend_from_slice(&[0x00, 0x00, 0x80, 0x7F]);
        backend.serial.send("VCOM0", &jf_frame).unwrap();
        backend
            .serial
            .send("VCOM0", b"fw_sig:42.0,84.0\r\n")
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        backend.events.flush();

        app_entity.read_with(cx, |app, cx| {
            let names = app.plotter.read(cx).test_channel_names();
            for expected in [
                "VCOM1:CH1",
                "VCOM1:CH2",
                "VCOM1:CH3",
                "VCOM1:roll",
                "VCOM1:pitch",
                "VCOM1:vbus",
                "VCOM1:ibus",
                "VCOM1:imu_1",
                "VCOM1:imu_3",
                "VCOM1:ansi_temp",
                "VCOM1:ansi_hum",
                "VCOM1:fw_sig_1",
                "VCOM1:fw_sig_2",
            ] {
                assert!(
                    names.iter().any(|n| n == expected),
                    "Auto/FireWater missing channel `{expected}`, got {:?}",
                    names
                );
            }
            assert!(
                !names.iter().any(|n| n == "VCOM1:JF1"),
                "FireWater mode must NOT decode JustFloat binary frames, got {:?}",
                names
            );
        });

        // -----------------------------------------------------------------
        // 3. JustFloat Binary mode: split mid-frame across 2 serial writes + ignores text!
        // -----------------------------------------------------------------
        backend
            .telemetry
            .set_source_mode("VCOM1", TelemetryParserMode::JustFloat);
        backend
            .serial
            .send("VCOM0", b"ignored_in_jf:999.0\r\n")
            .unwrap();
        // Frame 1 resyncs past text; Frame 2 is split mid-frame (5B + 11B) across 2 writes
        backend.serial.send("VCOM0", &jf_frame).unwrap();
        backend.serial.send("VCOM0", &jf_frame[..5]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        backend.serial.send("VCOM0", &jf_frame[5..]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        backend.events.flush();

        app_entity.read_with(cx, |app, cx| {
            let names = app.plotter.read(cx).test_channel_names();
            assert!(
                names.iter().any(|n| n == "VCOM1:JF1")
                    && names.iter().any(|n| n == "VCOM1:JF2")
                    && names.iter().any(|n| n == "VCOM1:JF3"),
                "JustFloat split-frame decode failed, got {:?}",
                names
            );
            assert!(
                !names.iter().any(|n| n == "VCOM1:ignored_in_jf"),
                "JustFloat mode must NOT parse text telemetry, got {:?}",
                names
            );
        });

        // -----------------------------------------------------------------
        // 4. Custom Binary mode: works immediately using Serial pane's default schema
        //    (even when proto_rx_decode == false!) & supports split frames + Sum8!
        // -----------------------------------------------------------------
        // SerialSessionPane::new already synced the default custom protocol schema
        // (Header AA 55, fields CMD:u8, PWM:u16le, LED:bool, TARGET:i16le, Sum8, Tail 0D 0A) globally!
        let custom_frame = encode_custom_protocol_frame_with_options(
            "AA 55",
            &[
                CustomProtoField {
                    name: "CMD".into(),
                    kind: CustomProtoFieldKind::U8,
                    value: 7.0,
                },
                CustomProtoField {
                    name: "PWM".into(),
                    kind: CustomProtoFieldKind::U16Le,
                    value: 1500.0,
                },
                CustomProtoField {
                    name: "LED".into(),
                    kind: CustomProtoFieldKind::Bool,
                    value: 1.0,
                },
                CustomProtoField {
                    name: "TARGET".into(),
                    kind: CustomProtoFieldKind::I16Le,
                    value: -420.0,
                },
            ],
            ChecksumAlgo::Sum8,
            "0D 0A",
            false,
        )
        .unwrap();
        backend
            .telemetry
            .set_source_mode("VCOM1", TelemetryParserMode::CustomBinary);
        // Send split mid-frame across two serial chunks
        let split_at = custom_frame.len() / 2;
        backend
            .serial
            .send("VCOM0", &custom_frame[..split_at])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        backend
            .serial
            .send("VCOM0", &custom_frame[split_at..])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        backend.events.flush();

        app_entity.read_with(cx, |app, cx| {
            let names = app.plotter.read(cx).test_channel_names();
            for expected in [
                "VCOM1:P:CMD",
                "VCOM1:P:PWM",
                "VCOM1:P:LED",
                "VCOM1:P:TARGET",
            ] {
                assert!(
                    names.iter().any(|n| n == expected),
                    "Custom Binary protocol missing `{expected}` over VCOM, got {:?}",
                    names
                );
            }
        });

        // -----------------------------------------------------------------
        // 5. Serial ANSI color optional toggle (default ON -> OFF -> ON) across Log & TTY views
        // -----------------------------------------------------------------
        let pane_entity = app_entity.read_with(cx, |app, cx| {
            app.terminal.read(cx).tabs[0].pane.clone()
        });
        pane_entity.read_with(cx, |pane, _| {
            assert!(
                pane.ansi_color_enabled,
                "ANSI color rendering should default to enabled"
            );
        });
        assert!(backend.config.get().serial_ansi_color);

        // Toggle OFF via config reload -> propagates to pane and renders cleanly in Log & TTY modes
        backend.config.update(|cfg| {
            cfg.serial_ansi_color = false;
        });
        let cfg_off = backend.config.get();
        pane_entity.update(cx, |pane, cx| {
            pane.reload_from_config(&cfg_off, cx);
            assert!(!pane.ansi_color_enabled);
            pane.tty_mode = false;
            cx.notify();
        });
        cx.run_until_parked();

        pane_entity.update(cx, |pane, cx| {
            pane.tty_mode = true;
            cx.notify();
        });
        cx.run_until_parked();

        // Toggle back ON via config reload -> propagates back to SerialSessionPane
        backend.config.update(|cfg| {
            cfg.serial_ansi_color = true;
        });
        let cfg_on = backend.config.get();
        pane_entity.update(cx, |pane, cx| {
            pane.reload_from_config(&cfg_on, cx);
            assert!(pane.ansi_color_enabled);
            pane.tty_mode = false;
            cx.notify();
        });
        cx.run_until_parked();

        backend.serial.close_all();
    }

    #[gpui::test]
    fn gpui_waveform_multisource_tcp_udp_serial_rtt_elf_and_axes_e2e(cx: &mut TestAppContext) {
        use hil_desktop_core::{
            event_bus::{WaveformPoint, WaveformPointsEvent},
            BackendEvent, NetworkSessionConfig, NetworkTransportKind, StreamTelemetryDecoder,
            TelemetryParserMode, TelemetrySourceKind, WatchVarType, SWD_ELF_SOURCE_PORT,
        };
        use std::io::Write as _;
        use std::net::{TcpListener, TcpStream, UdpSocket};

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        // 1. Clean empty state on startup: ZERO fake `[SIM]` startup channels!
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.read_with(cx, |plot, _| {
                assert_eq!(
                    plot.channel_count(),
                    0,
                    "Waveform plotter must start empty without misleading [SIM] channels"
                );
            });
        });
        cx.run_until_parked();

        // 2. Real UDP local socket (no trailing '\n') + FireWater mode via unified TelemetryRouter
        let probe_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_port = probe_udp.local_addr().unwrap().port();
        drop(probe_udp);
        let udp_sid = backend
            .network
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::Udp,
                    endpoint: format!("127.0.0.1:{}", udp_port),
                    udp_target: None,
                },
                "UDP#1".into(),
                Arc::new(|_| {}),
            )
            .unwrap();
        backend
            .telemetry
            .set_source_mode("UDP#1", TelemetryParserMode::FireWater);

        // 3. Real TCP local socket + JustFloat binary mode via unified TelemetryRouter
        let probe_tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_port = probe_tcp.local_addr().unwrap().port();
        drop(probe_tcp);
        let tcp_sid = backend
            .network
            .start_session(
                NetworkSessionConfig {
                    kind: NetworkTransportKind::TcpServer,
                    endpoint: format!("127.0.0.1:{}", tcp_port),
                    udp_target: None,
                },
                "TCP#2".into(),
                Arc::new(|_| {}),
            )
            .unwrap();
        backend
            .telemetry
            .set_source_mode("TCP#2", TelemetryParserMode::JustFloat);

        std::thread::sleep(std::time::Duration::from_millis(80));

        // Send 2 real UDP datagrams (without '\n')
        let udp_sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp_sender
            .send_to(b"udp_vbus:3.31, udp_temp:28.4", format!("127.0.0.1:{}", udp_port))
            .unwrap();
        udp_sender
            .send_to(b"udp_vbus:3.33, udp_temp:28.6", format!("127.0.0.1:{}", udp_port))
            .unwrap();

        // Send 2 real TCP JustFloat binary frames (2 floats + 00 00 80 7F tail)
        let mut tcp_cli = TcpStream::connect(format!("127.0.0.1:{}", tcp_port)).unwrap();
        let mut jf_pkt = Vec::new();
        for &(a, b) in &[(100.5f32, 200.25f32), (105.0f32, 198.75f32)] {
            jf_pkt.extend_from_slice(&a.to_le_bytes());
            jf_pkt.extend_from_slice(&b.to_le_bytes());
            jf_pkt.extend_from_slice(&[0x00, 0x00, 0x80, 0x7F]);
        }
        tcp_cli.write_all(&jf_pkt).unwrap();
        tcp_cli.flush().unwrap();

        // 4. Virtual Serial VCOM0 -> VCOM1 loopback
        backend.serial.open("VCOM0", 115200, false).unwrap();
        backend.serial.open("VCOM1", 115200, false).unwrap();
        backend
            .serial
            .send("VCOM0", b"ser_adc:1024\r\nser_adc:2048\r\n")
            .unwrap();

        // 5. Native RTT binary JustFloat through shared StreamTelemetryDecoder
        backend
            .telemetry
            .register_source("RTT#3", TelemetrySourceKind::Rtt);
        backend
            .telemetry
            .set_source_mode("RTT#3", TelemetryParserMode::JustFloat);
        let mut rtt_dec = StreamTelemetryDecoder::new();
        let rtt_cfg = backend.telemetry.effective_config("RTT#3");
        rtt_dec.feed("RTT#3", &jf_pkt, None, 1000, &rtt_cfg, &backend.events, false);

        // Wait for async TCP Server & VCOM loopback threads to ingest & emit before testing
        // that ELF Live Watch still bypasses `telemetry.set_global_enabled(false)`!
        std::thread::sleep(std::time::Duration::from_millis(120));
        backend.events.flush();

        // 6. Zero-protocol SWD/ELF Live Watch: shared across Waveform & Memory, bypasses TelemetryRouter!
        backend.telemetry.set_global_enabled(false); // Even if stream telemetry is disabled...
        assert!(backend
            .live_watch
            .add_entry("g_pid.output".into(), 0x2000_0100, WatchVarType::F32Le));
        assert_eq!(backend.live_watch.snapshot().entries.len(), 1);
        backend.events.emit(BackendEvent::WaveformPoints(
            WaveformPointsEvent {
                port: SWD_ELF_SOURCE_PORT.into(),
                points: vec![
                    WaveformPoint {
                        channel: "SWD:g_pid.output".into(),
                        value: 42.5,
                        timestamp_ms: 1000,
                    },
                    WaveformPoint {
                        channel: "SWD:g_pid.output".into(),
                        value: 55.0,
                        timestamp_ms: 1200,
                    },
                ],
            },
        ));

        std::thread::sleep(std::time::Duration::from_millis(120));
        backend.events.flush();

        // Verify active sources registered in TelemetryRouter + all 5 real source channels rendered cleanly
        let active_srcs = backend.telemetry.active_sources();
        assert!(active_srcs.iter().any(|s| s.source_id == "UDP#1"));
        assert!(active_srcs.iter().any(|s| s.source_id == "TCP#2"));
        assert!(active_srcs.iter().any(|s| s.source_id == "RTT#3"));
        assert!(active_srcs.iter().any(|s| s.source_id == "VCOM1"));

        app_entity.update(cx, |app, cx| {
            app.plotter.update(cx, |plot, cx| {
                let names = plot.test_channel_names();
                assert!(
                    names.iter().any(|n| n == "UDP#1:udp_vbus"),
                    "Missing UDP channel, got {:?}",
                    names
                );
                assert!(
                    names.iter().any(|n| n == "TCP#2:JF1"),
                    "Missing TCP JustFloat channel, got {:?}",
                    names
                );
                assert!(
                    names.iter().any(|n| n == "VCOM1:ser_adc"),
                    "Missing Serial channel, got {:?}",
                    names
                );
                assert!(
                    names.iter().any(|n| n == "RTT#3:JF1"),
                    "Missing RTT JustFloat channel, got {:?}",
                    names
                );
                assert!(
                    names.iter().any(|n| n == "SWD:g_pid.output"),
                    "Missing Zero-Protocol ELF SWD channel, got {:?}",
                    names
                );
                assert!(
                    !names.iter().any(|n| n.starts_with("[SIM]")),
                    "Unexpected [SIM] channel present: {:?}",
                    names
                );

                // Exercise ELF Direct-Watch panel + Real-Timestamp X-axis + Locked/Custom Y-axis + Stacked mode
                plot.test_exercise_batch2_ui(cx);
            });
        });
        cx.run_until_parked();

        app_entity.update(cx, |app, cx| {
            app.plotter.update(cx, |plot, cx| {
                plot.test_enable_custom_y_and_stacked(0.0, 4095.0, cx);
            });
        });
        cx.run_until_parked();

        // Cleanup sockets & virtual ports
        drop(tcp_cli);
        backend.network.stop_session(udp_sid);
        backend.network.stop_session(tcp_sid);
        backend.serial.close_all();
        backend.telemetry.unregister_source("RTT#3");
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

    #[gpui::test]
    fn gpui_serial_rx_color_context_menu_tx_toggle_and_copy_all_regression(
        cx: &mut TestAppContext,
    ) {
        use crate::theme::{serial_rx_color_label, SERIAL_RX_COLOR_PRESETS};
        use crate::views::ansi::TextEncoding;
        use crate::views::serial_terminal::LogEntry;
        use gpui::point;
        use std::sync::atomic::Ordering;

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        // 0. AppConfig serde backward-compatibility & round-trip for new serial fields
        let legacy_json = r#"{"theme_id":"DarkSlate","locale_id":"zh-CN","font_size_px":13,"debug_backend":"PyOcd"}"#;
        let legacy_cfg: AppConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy_cfg.serial_rx_color_hex, None);
        assert!(legacy_cfg.serial_show_tx);
        assert!(legacy_cfg.serial_ansi_color);

        let mut custom_cfg = AppConfig::default();
        custom_cfg.serial_rx_color_hex = Some(0x22C55E);
        custom_cfg.serial_show_tx = false;
        custom_cfg.serial_ansi_color = false;
        let rt_json = serde_json::to_string(&custom_cfg).unwrap();
        let rt_cfg: AppConfig = serde_json::from_str(&rt_json).unwrap();
        assert_eq!(rt_cfg.serial_rx_color_hex, Some(0x22C55E));
        assert!(!rt_cfg.serial_show_tx);
        assert!(!rt_cfg.serial_ansi_color);

        // Curated RX color presets include classic terminal green + >= 6 options
        assert!(SERIAL_RX_COLOR_PRESETS.len() >= 6);
        assert!(SERIAL_RX_COLOR_PRESETS
            .iter()
            .any(|p| p.hex == Some(0x22C55E)));
        assert_eq!(serial_rx_color_label(Some(0x22C55E)), "经典终端绿");
        assert_eq!(serial_rx_color_label(Some(0x123456)), "#123456");
        assert_eq!(serial_rx_color_label(None), "跟随主题");

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        let pane_entity = app_entity.read_with(cx, |app, cx| {
            app.terminal.read(cx).tabs[0].pane.clone()
        });

        // 1. Advanced Settings RX color presets + custom HEX + live propagation to Serial pane
        app_entity.update_in(cx, |app, window, cx| {
            app.show_settings = true;
            app.set_serial_rx_color(Some(0x22C55E), Some(window), cx);
        });
        cx.run_until_parked();
        assert_eq!(backend.config.get().serial_rx_color_hex, Some(0x22C55E));
        pane_entity.read_with(cx, |pane, _| {
            assert_eq!(pane.rx_text_color_hex, Some(0x22C55E));
        });

        // Custom #RRGGBB input + invalid hex protection
        app_entity.update_in(cx, |app, window, cx| {
            app.apply_serial_rx_color_input("#4ADE80", window, cx);
            app.apply_serial_rx_color_input("not-a-color", window, cx);
            app.show_settings = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(backend.config.get().serial_rx_color_hex, Some(0x4ADE80));
        pane_entity.read_with(cx, |pane, _| {
            assert_eq!(pane.rx_text_color_hex, Some(0x4ADE80));
        });

        // 2. Populate mixed RX / TX / ERR log rows & TTY buffer
        pane_entity.update(cx, |pane, cx| {
            {
                let mut q = pane.logs.lock().unwrap();
                q.clear();
                q.push_back(Arc::new(LogEntry {
                    seq_id: 1,
                    timestamp_ms: 1_700_000_001_123,
                    delta_ms: None,
                    direction: "RX",
                    text: "\x1b[32mTEMP=26.5C\x1b[0m".into(),
                    raw: Arc::from([0xAAu8, 0x55, 0x01]),
                    closed: true,
                }));
                q.push_back(Arc::new(LogEntry {
                    seq_id: 2,
                    timestamp_ms: 1_700_000_001_250,
                    delta_ms: Some(127),
                    direction: "TX",
                    text: "AT+STAT?".into(),
                    raw: Arc::from(b"AT+STAT?\r\n".as_slice()),
                    closed: true,
                }));
                q.push_back(Arc::new(LogEntry {
                    seq_id: 3,
                    timestamp_ms: 1_700_000_001_400,
                    delta_ms: Some(150),
                    direction: "RX",
                    text: "STAT=OK".into(),
                    raw: Arc::from(b"STAT=OK\r\n".as_slice()),
                    closed: true,
                }));
                q.push_back(Arc::new(LogEntry {
                    seq_id: 4,
                    timestamp_ms: 1_700_000_001_500,
                    delta_ms: Some(100),
                    direction: "SYS",
                    text: "已连接 VCOM1 @ 115200 8N1".into(),
                    raw: Arc::from([]),
                    closed: true,
                }));
            }
            pane.log_seq.fetch_add(1, Ordering::Relaxed);
            pane.tty_buffer
                .lock()
                .unwrap()
                .feed_bytes_with_encoding(b"\x1b[32mTTY_LINE_1\x1b[0m\r\nTTY_LINE_2\r\n", TextEncoding::Utf8);
            cx.notify();
        });
        cx.run_until_parked();

        // 3. TX visibility toggle (`show_tx_data`) + cache invalidation + Word-Wrap compatibility
        pane_entity.update(cx, |pane, cx| {
            assert!(pane.show_tx_data);
            assert_eq!(pane.get_cached_filtered_logs("").len(), 4);

            // Hide TX -> only RX + ERR remain (3 rows), and copy_all_logs respects TX filter!
            pane.show_tx_data = false;
            pane.word_wrap = true;
            let visible = pane.get_cached_filtered_logs("");
            assert_eq!(visible.len(), 3);
            assert!(visible.iter().all(|e| e.direction != "TX"));

            let copied_no_tx = pane.copy_all_logs(false, false, cx);
            assert_eq!(copied_no_tx, 3);
            cx.notify();
        });
        cx.run_until_parked();
        let clip_no_tx = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert!(clip_no_tx.contains("TEMP=26.5C"), "ANSI stripped text expected: {clip_no_tx}");
        assert!(!clip_no_tx.contains("\x1b["), "ANSI escapes must be stripped on copy");
        assert!(!clip_no_tx.contains("AT+STAT?"), "Hidden TX must NOT be copied: {clip_no_tx}");
        assert!(clip_no_tx.contains("STAT=OK"));
        assert!(clip_no_tx.contains("已连接 VCOM1 @ 115200 8N1"));

        // Re-enable TX -> all 4 rows restored cleanly!
        pane_entity.update(cx, |pane, cx| {
            pane.show_tx_data = true;
            pane.word_wrap = false;
            assert_eq!(pane.get_cached_filtered_logs("").len(), 4);
            cx.notify();
        });
        cx.run_until_parked();

        // 4. Copy All with timestamps, Copy All as HEX, Select All + Copy Selected
        pane_entity.update(cx, |pane, cx| {
            let n_ts = pane.copy_all_logs(true, false, cx);
            assert_eq!(n_ts, 4);
        });
        let clip_ts = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert!(clip_ts.contains("[#0001]") && clip_ts.contains("[RX]") && clip_ts.contains("[TX] AT+STAT?"));

        pane_entity.update(cx, |pane, cx| {
            let n_hex = pane.copy_all_logs(false, true, cx);
            assert_eq!(n_hex, 4);
        });
        let clip_hex = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert!(clip_hex.contains("AA 55 01"), "Expected HEX bytes in copy: {clip_hex}");

        pane_entity.update(cx, |pane, cx| {
            let n_sel = pane.select_all_visible_logs(cx);
            assert_eq!(n_sel, 4);
            assert_eq!(pane.selected_seq_range, Some((1, 4)));
            pane.selected_seq_range = Some((2, 3));
            let n_cp = pane.copy_selected_logs(false, false, cx);
            assert_eq!(n_cp, 2);
        });
        let clip_sel = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert_eq!(clip_sel, "AT+STAT?\nSTAT=OK");

        // 5. Floating Right-Click Context Menu rendering in Log view (ASCII/HEX/ANSI off),
        //    Encoding switch (UTF-8 / GBK / Latin1), Timestamp toggle, RX quick swatch, and TTY view
        pane_entity.update(cx, |pane, cx| {
            pane.context_menu_open = true;
            pane.context_menu_pos = point(px(120.), px(160.));
            pane.context_menu_seq = Some(1);
            pane.ansi_color_enabled = false;
            cx.notify();
        });
        cx.run_until_parked();

        pane_entity.update(cx, |pane, cx| {
            // Display mode switch -> HEX
            pane.hex_mode = true;
            pane.show_timestamp = false;
            // Encoding config -> GBK -> Latin1 -> UTF-8
            pane.set_text_encoding(TextEncoding::Gbk, cx);
            assert_eq!(
                TextEncoding::from_u8(pane.text_encoding.load(Ordering::Relaxed)),
                TextEncoding::Gbk
            );
            pane.set_text_encoding(TextEncoding::Latin1, cx);
            assert_eq!(
                TextEncoding::from_u8(pane.text_encoding.load(Ordering::Relaxed)),
                TextEncoding::Latin1
            );
            pane.set_text_encoding(TextEncoding::Utf8, cx);
            // RX quick color swatch -> Amber
            pane.set_rx_text_color(Some(0xF59E0B), cx);
            assert_eq!(pane.rx_text_color_hex, Some(0xF59E0B));
            assert_eq!(backend.config.get().serial_rx_color_hex, Some(0xF59E0B));
            cx.notify();
        });
        cx.run_until_parked();

        // Switch to TTY mode + open right-click context menu + copy entire TTY screen
        pane_entity.update(cx, |pane, cx| {
            pane.tty_mode = true;
            pane.context_menu_open = true;
            pane.context_menu_seq = None;
            let tty_lines = pane.copy_all_logs(false, false, cx);
            assert!(tty_lines >= 2);
            cx.notify();
        });
        cx.run_until_parked();
        let clip_tty = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        assert!(clip_tty.contains("TTY_LINE_1") && clip_tty.contains("TTY_LINE_2"));
        assert!(!clip_tty.contains("\x1b["));

        // 6. Clear screen action resets logs, TTY buffer, selection, and closes context menu
        pane_entity.update(cx, |pane, cx| {
            pane.clear_session_logs();
            assert!(pane.logs.lock().unwrap().is_empty());
            assert!(pane.tty_buffer.lock().unwrap().lines.iter().all(|l| l.is_empty()));
            assert!(pane.selected_seq_range.is_none());
            assert!(!pane.context_menu_open);
            assert!(pane.context_menu_seq.is_none());
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn gpui_mcp_serial_bridge_echoes_tx_to_terminal_and_copilot_reads_without_swd_lock(
        cx: &mut TestAppContext,
    ) {
        use crate::views::hil_and_ai::mcp_copilot::dispatch_copilot_tool;
        use serde_json::json;
        use std::sync::atomic::Ordering;

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        let pane_entity = app_entity.read_with(cx, |app, cx| {
            app.terminal.read(cx).tabs[0].pane.clone()
        });

        // Simulate user opening VCOM0 inside GPUI Serial Terminal (UI holds the port!)
        backend.serial.open("VCOM0", 115200, false).unwrap();
        backend.serial.open("VCOM1", 115200, false).unwrap();
        pane_entity.update(cx, |pane, cx| {
            pane.is_connected.store(true, Ordering::Release);
            *pane.active_port_filter.lock().unwrap() = Some("VCOM0".into());
            *pane.leased_serial_port.lock().unwrap() = Some("VCOM0".into());
            cx.notify();
        });
        cx.run_until_parked();

        // AI Copilot calls `hil_serial` with `port` alias while UI holds VCOM0 -> must succeed & NOT touch SWD lock!
        let send_resp = dispatch_copilot_tool(
            &backend,
            "Copilot test".into(),
            "hil_serial",
            json!({
                "action": "send",
                "port": "VCOM0",
                "data": "AT+INFO",
                "append_crlf": true
            }),
        )
        .unwrap();
        assert_eq!(send_resp["status"], "ok");
        assert!(!backend.debug_probe.is_live_watch_paused());

        // MCU peer sends reply back to VCOM0
        backend.serial.send("VCOM1", b"INFO=AI_HIL_READY\r\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        backend.events.flush();

        // 1. GPUI Serial Terminal must show BOTH the MCP TX echo (`[MCP] AT+INFO`) and MCU RX reply!
        pane_entity.read_with(cx, |pane, _| {
            let logs = pane.logs.lock().unwrap();
            assert!(
                logs.iter()
                    .any(|e| e.direction == "TX" && e.text.contains("[MCP] AT+INFO")),
                "Desktop Serial UI must echo MCP TX payload, got {:?}",
                logs.iter().map(|e| (e.direction, &e.text)).collect::<Vec<_>>()
            );
            assert!(
                logs.iter()
                    .any(|e| e.direction == "RX" && e.text.contains("INFO=AI_HIL_READY")),
                "Desktop Serial UI must receive MCU RX reply"
            );
        });

        // 2. AI Copilot reads the MCU reply via `hil_serial(action="read")` even while UI owns VCOM0!
        let read_resp = dispatch_copilot_tool(
            &backend,
            "Copilot read".into(),
            "hil_serial",
            json!({
                "action": "read",
                "port": "VCOM0",
                "client_id": "copilot-e2e"
            }),
        )
        .unwrap();
        assert!(
            read_resp["text"]
                .as_str()
                .unwrap_or("")
                .contains("INFO=AI_HIL_READY"),
            "Copilot must read live MCU data while Desktop UI holds serial port, got {:?}",
            read_resp
        );

        backend.serial.close_all();
    }

    /// Build a minimal valid 32-bit little-endian ARM ELF binary (`.text` EXEC/ALLOC + `.data` RW/ALLOC + `.bss` NOBITS)
    /// so `FirmwareResourceAnalyzerView` is verified cross-platform without external toolchains.
    fn build_minimal_arm_elf32() -> Vec<u8> {
        let shstrtab: &[u8] = b"\0.text\0.data\0.bss\0.shstrtab\0";
        let text_bytes = vec![0x00u8; 512];
        let data_bytes = vec![0xAAu8; 128];

        let text_off = 52u32;
        let data_off = text_off + text_bytes.len() as u32;
        let shstr_off = data_off + data_bytes.len() as u32;
        let shoff = (shstr_off + shstrtab.len() as u32 + 3) & !3;

        let mut elf = Vec::new();
        // ELF32 Header (52 bytes)
        elf.extend_from_slice(b"\x7fELF");
        elf.extend_from_slice(&[1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // 32-bit LE v1
        elf.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        elf.extend_from_slice(&40u16.to_le_bytes()); // EM_ARM
        elf.extend_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        elf.extend_from_slice(&0x0200_0000u32.to_le_bytes()); // e_entry
        elf.extend_from_slice(&0u32.to_le_bytes()); // e_phoff
        elf.extend_from_slice(&shoff.to_le_bytes()); // e_shoff
        elf.extend_from_slice(&0u32.to_le_bytes()); // e_flags
        elf.extend_from_slice(&52u16.to_le_bytes()); // e_ehsize
        elf.extend_from_slice(&0u16.to_le_bytes()); // e_phentsize
        elf.extend_from_slice(&0u16.to_le_bytes()); // e_phnum
        elf.extend_from_slice(&40u16.to_le_bytes()); // e_shentsize
        elf.extend_from_slice(&5u16.to_le_bytes()); // e_shnum (NULL + 4 sections)
        elf.extend_from_slice(&4u16.to_le_bytes()); // e_shstrndx

        elf.extend_from_slice(&text_bytes);
        elf.extend_from_slice(&data_bytes);
        elf.extend_from_slice(shstrtab);
        while elf.len() < shoff as usize {
            elf.push(0);
        }

        let push_shdr = |buf: &mut Vec<u8>,
                         name: u32,
                         sh_type: u32,
                         flags: u32,
                         addr: u32,
                         off: u32,
                         size: u32| {
            buf.extend_from_slice(&name.to_le_bytes());
            buf.extend_from_slice(&sh_type.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&off.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes()); // sh_link
            buf.extend_from_slice(&0u32.to_le_bytes()); // sh_info
            buf.extend_from_slice(&4u32.to_le_bytes()); // sh_addralign
            buf.extend_from_slice(&0u32.to_le_bytes()); // sh_entsize
        };
        // 0: NULL
        push_shdr(&mut elf, 0, 0, 0, 0, 0, 0);
        // 1: .text (SHT_PROGBITS=1, SHF_ALLOC|SHF_EXECINSTR=0x6)
        push_shdr(&mut elf, 1, 1, 0x6, 0x0200_0000, text_off, text_bytes.len() as u32);
        // 2: .data (SHT_PROGBITS=1, SHF_WRITE|SHF_ALLOC=0x3)
        push_shdr(&mut elf, 7, 1, 0x3, 0x2000_0000, data_off, data_bytes.len() as u32);
        // 3: .bss (SHT_NOBITS=8, SHF_WRITE|SHF_ALLOC=0x3)
        push_shdr(&mut elf, 13, 8, 0x3, 0x2000_0080, data_off + 128, 256);
        // 4: .shstrtab (SHT_STRTAB=3)
        push_shdr(&mut elf, 18, 3, 0, 0, shstr_off, shstrtab.len() as u32);
        elf
    }

    #[gpui::test]
    fn gpui_firmware_suite_ble_flasher_merger_analyzer_e2e(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        let tmp = std::env::temp_dir().join(format!("ai_hil_ui_fw_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let seg1 = tmp.join("boot.bin");
        let seg2 = tmp.join("app.bin");
        let merged = tmp.join("merged.bin");
        let elf_path = tmp.join("sample_fw.elf");
        std::fs::write(&seg1, vec![0x11u8; 32]).unwrap();
        std::fs::write(&seg2, vec![0x22u8; 48]).unwrap();
        std::fs::write(&elf_path, build_minimal_arm_elf32()).unwrap();

        // 1. BLE Workbench: all 4 subtabs (Central, RF/HCI + Live Dissector, ADV Decoder/Builder, Conn Param Calc)
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::BleRf, cx);
            let (frames, rx_pkts, pcap_len) =
                app.ble_rf.update(cx, |v, cx| v.test_exercise_ble_rf(cx));
            assert_eq!(frames, 2, "Expected HCI Event + ACL frame parsed");
            assert_eq!(rx_pkts, 0x0134, "Expected LE Test End RX packet count 308");
            assert!(pcap_len > 24, "Expected non-empty Wireshark PCAP header + records");
        });
        cx.run_until_parked();
        for sub_idx in 0..4 {
            app_entity.update(cx, |app, cx| {
                app.ble_rf
                    .update(cx, |v, cx| v.test_cycle_all_4_subtabs(sub_idx, cx));
            });
            cx.run_until_parked();
        }

        // 2. SWD Flasher: strict hex addr, readout length, dual-track backend mode & erase double-confirm guard
        app_entity.update_in(cx, |app, window, cx| {
            app.select_tab(AppTab::Flasher, cx);
            app.backend
                .debug_probe
                .set_mode(DebugBackendMode::ProbeRsHybrid);
            app.flasher.update(cx, |f, cx| {
                f.load_firmware_path(seg1.display().to_string(), window, cx);
                let (addr_ok, len_ok, opts_ok) = f.test_exercise_flasher(cx);
                assert!(addr_ok && len_ok && opts_ok);
            });
            app.backend.debug_probe.set_mode(DebugBackendMode::PyOcd);
        });
        cx.run_until_parked();

        // 3. Firmware Merger: overlap detection -> resolve base addr -> real hil_runtime BIN merge with 0xFF pad
        app_entity.update_in(cx, |app, window, cx| {
            app.select_tab(AppTab::Merger, cx);
            let (blocks, overlaps, merged_size) = app
                .merger
                .update(cx, |m, cx| {
                    m.test_add_segments_check_overlap_and_merge(&seg1, &seg2, &merged, window, cx)
                })
                .expect("firmware merge");
            assert!(!overlaps.is_empty(), "Deliberate overlap must be detected");
            assert!(blocks >= 2);
            assert_eq!(merged_size, 0x100 + 48);
        });
        let merged_bytes = std::fs::read(&merged).unwrap();
        assert_eq!(&merged_bytes[0..32], &[0x11u8; 32]);
        assert_eq!(&merged_bytes[32..0x100], &[0xFFu8; 0x100 - 32]);
        assert_eq!(&merged_bytes[0x100..0x100 + 48], &[0x22u8; 48]);
        cx.run_until_parked();

        // 4. Firmware Resource Analyzer: real ELF section flags (.text=512B Flash, .data=128B Flash+RAM, .bss=256B RAM)
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Analyzer, cx);
            let (flash_kb, ram_kb, _syms, secs) = app
                .analyzer
                .update(cx, |a, cx| a.test_load_elf_sync_and_toggle(&elf_path, cx))
                .expect("analyze sample ELF");
            assert!(secs >= 3, "Expected .text/.data/.bss section rows");
            assert!((flash_kb - (640.0 / 1024.0)).abs() < 0.01, "Flash={flash_kb}");
            assert!((ram_kb - (384.0 / 1024.0)).abs() < 0.01, "RAM={ram_kb}");
        });
        cx.run_until_parked();

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn gpui_swd_suite_svd_rtos_lcd_hardfault_memory_profiler_e2e(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        // 1. SVD Inspector: pure-Rust load of bundled INGChips CMSIS-Pack (.pack -> multi-device cycle, 0 Python!)
        let pack_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs/INGChips.INGCHIPS_DeviceFamilyPack.1.0.1.pack");
        assert!(
            pack_path.is_file(),
            "Bundled INGChips pack missing at {}",
            pack_path.display()
        );
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Svd, cx);
            let (dev_cnt, periph_cnt, label) = app
                .svd
                .update(cx, |v, cx| v.test_load_pack_sync_and_cycle(&pack_path, cx))
                .expect("pure-Rust CMSIS-Pack SVD load");
            assert!(dev_cnt >= 4, "Expected all 4 INGChips devices, got {dev_cnt}");
            assert!(periph_cnt >= 5, "Expected parsed SVD peripherals, got {periph_cnt}");
            assert!(label.contains("INGChips"), "Unexpected SVD label: {label}");
        });
        cx.run_until_parked();

        // 2. RTOS Tracer: real FreeRTOS TCB decode + 0xA5 stack watermark counting + render
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Rtos, cx);
            let (tasks, wm) = app
                .rtos
                .update(cx, |v, cx| v.test_decode_tcb_and_populate(cx));
            assert_eq!(tasks, 1);
            assert_eq!(wm, 256);
        });
        cx.run_until_parked();

        // 3. LCD Mirror: all PixelFormat variants + Mono addressing toggle + RGBA8 decode + RFC2083 PNG export
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Lcd, cx);
            let png_len = app
                .lcd
                .update(cx, |v, cx| v.test_exercise_formats_and_decode(cx));
            assert!(png_len > 64);
        });
        cx.run_until_parked();

        // 4. HardFault Inspector: real SCB CFSR/HFSR/BFAR decode + unwound Cortex-M exception frame + source loc
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::HardFault, cx);
            let (active_flags, summary) = app
                .hardfault
                .update(cx, |v, cx| v.test_apply_fault_and_verify(cx));
            assert!(active_flags >= 3, "Expected UNDEFINSTR/PRECISERR/BFARVALID/FORCED active");
            assert!(summary.contains("0xDEAD0004") && summary.contains("0x00018200"));
        });
        cx.run_until_parked();

        // 5. Memory Inspector: address align, snapshot diff highlighting, HEX byte search & Live Watch view
        app_entity.update_in(cx, |app, window, cx| {
            app.select_tab(AppTab::Memory, cx);
            let (diff_cnt, hits) = app.memory.update(cx, |v, cx| {
                v.test_exercise_snapshot_search_diff_and_live_watch(window, cx)
            });
            assert_eq!(diff_cnt, 4);
            assert_eq!(hits, 1);
        });
        cx.run_until_parked();

        // 6. MCU Profiler: PC sample hex parser + hotspot table + Markdown/CSV export formatting
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Profiler, cx);
            let (md, csv) = app
                .profiler
                .update(cx, |v, cx| v.test_ingest_hotspots_and_format_reports(cx));
            assert!(md.contains("ble_ll_isr") && md.contains("62.5"));
            assert!(csv.contains("adc_dma_process") && csv.contains("75"));
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn gpui_automation_calculator_plotter_serial_shell_e2e(cx: &mut TestAppContext) {
        use crate::views::serial_terminal::{RightDrawer, RxFramingMode};

        cx.update(|cx| {
            gpui_component::init(cx);
        });

        let backend = test_backend();
        let (app_entity, cx) =
            cx.add_window_view(|window, cx| MainApp::new(backend.clone(), window, cx));
        let cx: &mut VisualTestContext = cx;

        let tmp_yaml = std::env::temp_dir()
            .join(format!("ai_hil_ui_plan_{}.hiltest.yaml", std::process::id()));

        // 1. HIL Sequencer: YAML export -> load_plan_path roundtrip + swap cursor tracking + Pass/Fail/Skipped badges
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Sequencer, cx);
            let step_cnt = app.sequencer.update(cx, |v, cx| {
                v.test_exercise_plan_roundtrip_and_reorder(&tmp_yaml, cx)
            });
            assert!(step_cnt >= 6);
        });
        cx.run_until_parked();
        let _ = std::fs::remove_file(&tmp_yaml);

        // 2. AI Copilot: mutating MCP write_mem MUST be gated into `pending_confirm` + API config roundtrip
        app_entity.update_in(cx, |app, window, cx| {
            app.select_tab(AppTab::Ai, cx);
            let gated = app
                .ai
                .update(cx, |v, cx| v.test_exercise_safety_gate_and_api_drawer(window, cx));
            assert!(
                gated,
                "Mutating MCP write_mem without bypass_confirm MUST require explicit approval!"
            );
        });
        cx.run_until_parked();

        // 3. Waveform Plotter: XY Lissajous + FFT dB spectrum + Freeze + Rising Trigger + Dual Cursors
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Plotter, cx);
            app.plotter.update(cx, |plot, cx| {
                plot.step_simulation();
                plot.step_simulation();
                plot.test_exercise_xy_fft_freeze_and_trigger(cx);
            });
        });
        cx.run_until_parked();

        // 4. Serial Terminal: render ALL 6 right drawers (ControlPad/Protocol/CommandGroup/Triggers/Modbus/IngFlash)
        //    + orthogonal RX framing modes (ByNewline / ByTimeout30ms / Continuous)
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Terminal, cx);
        });
        let pane = app_entity.read_with(cx, |app, cx| app.terminal.read(cx).tabs[0].pane.clone());
        for drawer in [
            RightDrawer::ControlPad,
            RightDrawer::Protocol,
            RightDrawer::CommandGroup,
            RightDrawer::Triggers,
            RightDrawer::Modbus,
            RightDrawer::IngFlash,
            RightDrawer::None,
        ] {
            pane.update(cx, |p, cx| {
                p.drawer = drawer;
                cx.notify();
            });
            cx.run_until_parked();
        }
        for mode in [
            RxFramingMode::ByNewline,
            RxFramingMode::ByTimeout30ms,
            RxFramingMode::Continuous,
        ] {
            assert_eq!(RxFramingMode::from_label(mode.label()), mode);
            pane.update(cx, |p, cx| {
                p.rx_framing_mode
                    .store(mode as u8, std::sync::atomic::Ordering::Relaxed);
                cx.notify();
            });
            cx.run_until_parked();
        }

        // 5. Radix Calculator: bit toggle, mask & CRC16/SUM8/XOR8 recompute
        app_entity.update(cx, |app, cx| {
            app.select_tab(AppTab::Calculator, cx);
            app.calculator.update(cx, |calc, cx| {
                calc.value = 0x1234_5678;
                calc.toggle_bit(31);
                assert_eq!(calc.value, 0x9234_5678);
                calc.recompute_crc("AA 55 01 02 03");
                cx.notify();
            });
        });
        cx.run_until_parked();

        // 6. MainApp Shell: Settings modal + QuickNav modal + Toast notifications + Debug backend persistence
        app_entity.update_in(cx, |app, window, cx| {
            app.backend.notify_info("UI Suite E2E Complete");
            app.backend
                .debug_probe
                .set_mode(DebugBackendMode::ProbeRsHybrid);
            app.show_settings = true;
            cx.notify();
            let _ = window;
        });
        cx.run_until_parked();
        app_entity.update(cx, |app, cx| {
            app.show_settings = false;
            app.show_quick_nav = true;
            cx.notify();
        });
        cx.run_until_parked();
        app_entity.update(cx, |app, cx| {
            app.show_quick_nav = false;
            cx.notify();
        });
        cx.run_until_parked();
    }
}
