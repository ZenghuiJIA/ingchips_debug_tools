pub mod commands;
pub mod daemon;
pub mod hardware;
pub mod platform;
pub mod system_metrics;
#[cfg(test)]
mod update_tests;

use commands::AppState;
use daemon::process_manager::DaemonManager;
use hardware::serial_manager::SerialManager;
use std::sync::Arc;
use tauri::Manager;

fn log_debug(msg: &str) {
    #[cfg(target_os = "windows")]
    {
        platform::windows::environment::log_to_file(msg);
    }
    println!("[PID {}] {}", std::process::id(), msg);
}

#[cfg(debug_assertions)]
fn ensure_dev_server_running() {
    use std::net::TcpStream;
    use std::time::Duration;
    use std::process::Command;

    if let Ok(addr) = "127.0.0.1:5173".parse() {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return;
        }

        println!("[DevServerCheck] Port 5173 is offline. Automatically spawning Vite dev server...");
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/c", "pnpm", "run", "dev"]);
            c
        };
        #[cfg(not(target_os = "windows"))]
        let mut cmd = {
            let mut c = Command::new("pnpm");
            c.args(["run", "dev"]);
            c
        };
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let _ = cmd.spawn();

        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(100));
            if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
                println!("[DevServerCheck] Vite dev server is now online!");
                break;
            }
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(target_os = "windows")]
    {
        if !platform::windows::environment::ensure_environment_ready() {
            // Missing runtime and user was prompted, exit cleanly without hanging
            return;
        }
    }

    log_debug("[INIT] app_lib::run started");

    #[cfg(debug_assertions)]
    ensure_dev_server_running();

    // 1. Cleanup lingering background daemons before initializing
    daemon::process_manager::kill_all_daemons();

    let serial = Arc::new(SerialManager::new());
    let daemon = Arc::new(DaemonManager::new());
    let metrics = Arc::new(system_metrics::MetricsCollector::new());
    let network = Arc::new(hardware::network_manager::NetworkManager::new(
        Arc::clone(&serial.protocol_engine),
        Arc::clone(&serial.waveform_source),
    ));

    let serial_exit = Arc::clone(&serial);
    let network_exit = Arc::clone(&network);
    let daemon_exit = Arc::clone(&daemon);
    let serial_bridge = Arc::clone(&serial);

    let app = match tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .on_page_load(|window, payload| {
            log_debug(&format!("[PAGE_LOAD] {}: url={}, event={:?}", window.label(), payload.url(), payload.event()));
        })
        .setup(move |app| {
            log_debug("[SETUP] Tauri application setup hook triggered");
            let _ = crate::hardware::desktop_bridge::DesktopBridgeServer::start(app.handle().clone(), Arc::clone(&serial_bridge));
            for (label, window) in app.webview_windows() {
                log_debug(&format!("[SETUP] Found window: {}", label));
                if label == "main" {
                    platform::window_state::restore_window_state(&window);
                }
                log_debug(&format!("[SETUP] is_visible: {:?}", window.is_visible()));
                log_debug(&format!("[SETUP] show() result: {:?}", window.show()));
                log_debug(&format!("[SETUP] set_focus() result: {:?}", window.set_focus()));
                #[cfg(target_os = "windows")]
                {
                    log_debug(&format!("[SETUP] hwnd() result: {:?}", window.hwnd()));
                }
            }
            Ok(())
        })
        .manage(AppState {
            serial: Arc::clone(&serial),
            network: Arc::clone(&network),
            daemon: Arc::clone(&daemon),
            metrics: Arc::clone(&metrics),
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_serial_ports,
            commands::open_serial_port,
            commands::close_serial_port,
            commands::send_serial_data,
            commands::set_dtr,
            commands::set_rts,
            commands::get_mcp_bridge_mode,
            commands::set_mcp_bridge_mode,
            commands::reconfigure_serial_port,
            commands::execute_reset_sequence,
            commands::get_serial_status,
            commands::pyocd_list_probes,
            commands::hil_command,
            commands::embedded_debug_command,
            commands::serial_capture_read,
            commands::serial_capture_record,
            commands::serial_send_guarded,
            commands::capture_read_file,
            commands::capture_pick_file,
            commands::protocol_encode,
            commands::protocol_configure,
            commands::protocol_request,
            commands::protocol_cancel,
            commands::protocol_replay,
            commands::capture_read_csv,
            commands::protocol_plugin_analyze,
            commands::pyocd_read_registers,
            commands::pyocd_read_memory,
            commands::pyocd_write_memory,
            commands::pyocd_write_memory_byte,
            commands::pyocd_dump_memory_to_file,
            commands::pyocd_load_file_to_memory,
            commands::pyocd_flash_firmware,
            commands::pyocd_reset_target,
            commands::pyocd_diagnose_hardfault,
            commands::call_mcp_tool,
            commands::get_system_metrics,
            commands::jscope_parse_axf,
            commands::jscope_start_sampling,
            commands::jscope_stop_sampling,
            commands::analyze_firmware_resources,
            commands::pick_firmware_file,
            commands::pick_multiple_firmware_files,
            commands::pick_save_firmware_file,
            commands::inspect_firmware_file,
            commands::merge_hex_files,
            commands::merge_bin_files,
            commands::pick_pack_file,
            commands::svd_import_pack,
            commands::svd_get_devices,
            commands::svd_get_peripherals,
            commands::svd_get_registers,
            commands::svd_read_register,
            commands::svd_read_all_registers,
            commands::svd_write_register,
            commands::svd_write_field,
            commands::set_waveform_protocol,
            commands::clear_waveform_protocol,
            commands::list_active_serial_sessions,
            commands::set_waveform_source,
            commands::get_waveform_source,
            commands::compute_checksum,
            commands::modbus_build_request,
            commands::modbus_parse_response,
            commands::modbus_slave_handle_request,
            commands::dsp_measure_waveform,
            commands::dsp_compute_fft,
            commands::start_network_stream,
            commands::stop_network_stream,
            commands::list_network_streams,
            commands::send_network_data,
            commands::pyocd_detect_rtos,
            commands::pyocd_capture_framebuffer,
            commands::pyocd_sample_pc_trace,
            commands::parse_firmware_functions,
            commands::detect_lcd_framebuffer_symbol,
            commands::modbus_build_ascii_request,
            commands::ing_pick_ini_file,
            commands::ing_pick_firmware_file,
            commands::ing_parse_ini,
            commands::ing_start_flash,
            commands::ing_cancel_flash,
            commands::read_local_binary_file,
            commands::read_memory_image,
            commands::save_bytes_to_file,
            commands::append_bytes_to_file,
            commands::pick_save_trace_file,
            commands::pick_open_trace_file,
            commands::trim_system_memory,
            commands::open_release_page,
            commands::check_update_install_guard,
            commands::prepare_for_update,
        ])
        .build(tauri::generate_context!()) {
            Ok(a) => {
                log_debug("[BUILD] Tauri build context created successfully");
                a
            },
            Err(e) => {
                let msg = format!("BUILD ERROR: {:?}", e);
                log_debug(&msg);

                #[cfg(target_os = "windows")]
                {
                    let log_dir = platform::windows::environment::get_app_log_dir();
                    let _ = std::fs::write(log_dir.join("crash.log"), &msg);
                    let title_w: Vec<u16> = "AI-HIL Debugger - 窗口初始化失败\0".encode_utf16().collect();
                    let err_display = format!(
                        "图形界面引擎初始化失败：\n\n{:?}\n\n常见原因：系统缺少 Edge WebView2 运行时或缓存权限受限。\n日志目录：{:?}",
                        e, log_dir
                    );
                    let msg_w: Vec<u16> = err_display.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                            0 as _,
                            msg_w.as_ptr(),
                            title_w.as_ptr(),
                            windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR | windows_sys::Win32::UI::WindowsAndMessaging::MB_OK,
                        );
                    }
                }
                return;
            }
        };

    log_debug("[RUN] Entering app.run loop");
    app.run(move |_app_handle, event| {
        match &event {
            tauri::RunEvent::Ready => {
                log_debug("[EVENT] RunEvent::Ready");
            }
            tauri::RunEvent::WindowEvent { label, event, .. } => {
                if let tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed = event {
                    log_debug("[WINDOW_EVENT] Window closing, cleaning up all background processes...");
                    if let Some(win) = _app_handle.get_webview_window(&label) {
                        platform::window_state::save_window_state(&win);
                    }
                    crate::hardware::desktop_bridge::DesktopBridgeServer::stop();
                    let _ = serial_exit.close(None);
                    network_exit.stop_all();
                    daemon_exit.stop();
                }
            }
            tauri::RunEvent::Exit => {
                log_debug("[EVENT] RunEvent::Exit");
                crate::hardware::desktop_bridge::DesktopBridgeServer::stop();
                let _ = serial_exit.close(None);
                network_exit.stop_all();
                daemon_exit.stop();
            }
            tauri::RunEvent::ExitRequested { .. } => {
                log_debug("[EVENT] RunEvent::ExitRequested");
                let _ = serial_exit.close(None);
                daemon_exit.stop();
            }
            _ => {}
        }
    });
}
