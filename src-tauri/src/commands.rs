use crate::daemon::process_manager::DaemonManager;
use crate::hardware::network_manager::{NetworkManager, NetworkMode, NetworkStreamInfo};
use crate::hardware::serial_manager::{PortInfo, SerialManager};
use crate::system_metrics::SystemMetrics;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, State};

pub struct AppState {
    pub serial: Arc<SerialManager>,
    pub network: Arc<NetworkManager>,
    pub daemon: Arc<DaemonManager>,
    pub metrics: Arc<crate::system_metrics::MetricsCollector>,
}

#[tauri::command(async)]
pub fn embedded_debug_command(app: AppHandle,state:State<'_,AppState>,operation:String,arguments:Value)->Result<Value,String>{
    if !["get_debug_capabilities","analyze_instrumentation","analyze_crash_bundle","analyze_power_capture","start_debug_analysis","get_debug_analysis_status","stop_debug_analysis","get_debug_analysis_result"].contains(&operation.as_str()){return Err("Unsupported embedded debug operation".into());}
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(&operation,arguments)
}

/// The HIL service owns the task. This command only submits/queries short RPCs.
#[tauri::command(async)]
pub fn hil_command(app: AppHandle, state: State<'_, AppState>, operation: String, arguments: Value) -> Result<Value, String> {
    let allowed = ["validate_hiltest", "run_hiltest", "get_hiltest_status", "stop_hiltest", "get_hiltest_events", "get_hiltest_report"];
    if !allowed.contains(&operation.as_str()) {
        return Err("Unsupported HIL operation".into());
    }
    let jobs = hil_runtime::runner::Jobs::new(hil_runtime::runner::report_root());
    if operation == "run_hiltest" {
        // Reserve atomically before releasing any terminal. The validated plan
        // is the exact snapshot executed; duplicate requests cannot steal ports.
        // Stable desktop rejection contract: emitted only before any worker is started.
        let prepared = jobs.prepare(&arguments).map_err(|e| format!("HIL_NOT_STARTED: {e}"))?;
        if let Some(ports) = prepared.plan().pointer("/_resources/ports").and_then(Value::as_object) {
            for port in ports.keys() {
                if state.serial.list_active_sessions().contains(port) {
                    state.serial.close_and_notify(&app, Some(port), "串口已交给 HIL 后台任务；日志见测试运行窗口").map_err(|e|
                        format!("HIL_NOT_STARTED: 串口交接失败（此前已关闭端口需手动重连）: {e}"))?;
                }
            }
        }
        return jobs.start_prepared(prepared).map_err(|error|
            format!("HIL 启动失败（已交接的串口保持关闭，请在终端手动重连）: {error}"));
    }
    let id=arguments["run_id"].as_str().unwrap_or("");
    match operation.as_str(){
        "validate_hiltest"=>Ok(json!({"valid":true,"plan":hil_runtime::config::load_plan(&arguments)?})),
        "run_hiltest"=>jobs.start(&arguments),"get_hiltest_status"=>jobs.status(id),"get_hiltest_report"=>jobs.report(id),"stop_hiltest"=>jobs.stop(id),
        "get_hiltest_events"=>jobs.events(id,arguments["after"].as_u64().unwrap_or(0),arguments["limit"].as_u64().unwrap_or(200)as usize),_=>Err("Unsupported operation".into())
    }
}

#[tauri::command(async)]
pub fn list_serial_ports() -> Vec<PortInfo> {
    SerialManager::list_ports()
}

#[tauri::command(async)]
pub fn serial_capture_read(state: State<'_, AppState>, port_name: String, after: u64, limit: Option<usize>) -> Result<Value, String> {
    serde_json::to_value(state.serial.capture_page(&port_name, after, limit.unwrap_or(200))?).map_err(|e|e.to_string())
}
#[tauri::command(async)]
pub fn serial_capture_record(state: State<'_, AppState>, port_name: String, start: bool) -> Result<Value, String> {
    let root = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("AI-HIL-Debugger").join("captures");
    serde_json::to_value(state.serial.capture_record(&port_name, start, &root)?).map_err(|e|e.to_string())
}
#[tauri::command(async)]
pub fn serial_send_guarded(state: State<'_, AppState>, port_name: String, session_id: String, data: Vec<u8>) -> Result<usize, String> {
    state.serial.write_guarded(&data, Some(&port_name), Some(&session_id))
}
#[tauri::command(async)]
pub fn capture_read_file(path: String, after: usize, limit: Option<usize>) -> Result<Value, String> {
    hil_debug_core::capture::read_recording(std::path::Path::new(&path), after, limit.unwrap_or(500))
}
#[tauri::command(async)]
pub async fn capture_pick_file() -> Result<Option<String>, String> {
    Ok(rfd::AsyncFileDialog::new().set_title("打开记录 JSONL / CSV").add_filter("数据记录", &["jsonl", "csv"]).pick_file().await
        .map(|p|p.path().to_string_lossy().into_owned()))
}

#[tauri::command(async)]
pub fn protocol_encode(protocol: Value, values: Value) -> Result<Value,String> {
    let protocol:hil_debug_core::protocol::Protocol=serde_json::from_value(protocol).map_err(|e|e.to_string())?;
    let bytes=protocol.encode(values.as_object().ok_or("values must be an object")?)?;
    Ok(json!({"bytes":bytes,"hex":hil_debug_core::capture::hex(&bytes)}))
}
#[tauri::command(async)]
pub fn protocol_replay(protocol:Value,events:Vec<Value>)->Result<Value,String>{
    hil_debug_core::analysis::replay(serde_json::from_value(protocol).map_err(|e|e.to_string())?,&events)
}
#[tauri::command(async)]
pub fn capture_read_csv(path:String)->Result<String,String>{
    let metadata=std::fs::metadata(&path).map_err(|e|e.to_string())?;
    if metadata.len()>32*1024*1024{return Err("CSV preview limit is 32 MiB".into());}
    std::fs::read_to_string(path).map_err(|e|e.to_string())
}
#[tauri::command(async)]
pub fn protocol_plugin_analyze(app:AppHandle,state:State<'_,AppState>,plugin_path:String,payload:Value,timeout_ms:Option<u64>)->Result<Value,String>{
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc("protocol_plugin_analyze",json!({"plugin_path":plugin_path,"payload":payload,"timeout_ms":timeout_ms.unwrap_or(5000)}))
}
#[tauri::command(async)]
pub fn protocol_configure(state:State<'_,AppState>,port_name:String,protocol:Value)->Result<(),String>{
    state.serial.configure_protocol(&port_name,serde_json::from_value(protocol).map_err(|e|e.to_string())?)
}
#[tauri::command(async)]
pub fn protocol_request(state:State<'_,AppState>,port_name:String,session_id:String,request_id:String,protocol:Value,values:Value,expected:Value,timeout_ms:u64)->Result<Value,String>{
    state.serial.protocol_request(&port_name,&session_id,&request_id,serde_json::from_value(protocol).map_err(|e|e.to_string())?,
        values.as_object().ok_or("values must be an object")?.clone(),expected.as_object().ok_or("expected must be an object")?.clone(),timeout_ms)
}
#[tauri::command(async)]
pub fn protocol_cancel(state:State<'_,AppState>,port_name:String,session_id:String,request_id:String)->Result<(),String>{state.serial.protocol_cancel(&port_name,&session_id,&request_id)}

#[tauri::command(async)]
pub fn open_serial_port(
    app: AppHandle,
    state: State<'_, AppState>,
    port_name: String,
    baud_rate: u32,
    ram_start: Option<u64>,
    ram_size: Option<u64>,
    block_address: Option<u64>,
) -> Result<(), String> {
    if port_name.starts_with("RTT") {
        state.serial.open_rtt_prepared(app.clone(), &port_name, || {
            state.daemon.ensure_started(&app)?;
            let probe_type = if port_name.contains("J-Link") { "jlink" } else { "daplink" };
            let rtt_res = state.daemon.call_rpc("start_rtt", json!({
                "probe_type": probe_type,
                "ram_start": ram_start,
                "ram_size": ram_size,
                "block_address": block_address,
            }))?;
            rtt_bridge_port(&rtt_res)
        })
    } else {
        state.serial.open(app, &port_name, baud_rate)
    }
}

#[tauri::command(async)]
pub fn close_serial_port(
    app: AppHandle,
    state: State<'_, AppState>,
    port_name: Option<String>,
) -> Result<(), String> {
    if let Some(ref name) = port_name {
        if name.starts_with("TCP:") || name.starts_with("TCP-Client:") || name.starts_with("TCP-Server:") || name.starts_with("UDP:") {
            state.network.stop_stream_and_notify(&app, name);
            return Ok(());
        }
        if name.starts_with("RTT") {
            let _ = state.daemon.call_rpc("stop_rtt", json!({}));
        }
    } else {
        let _ = state.daemon.call_rpc("stop_rtt", json!({}));
    }
    state.serial.close_and_notify(&app, port_name.as_deref(), "连接已关闭")
}

#[tauri::command(async)]
pub fn send_serial_data(
    state: State<'_, AppState>,
    data: Vec<u8>,
    port_name: Option<String>,
) -> Result<usize, String> {
    if let Some(ref name) = port_name {
        if name.starts_with("TCP:") || name.starts_with("TCP-Client:") || name.starts_with("TCP-Server:") || name.starts_with("UDP:") {
            return state.network.write_data(name, &data);
        }
    }
    match state.serial.write_data(&data, port_name.as_deref()) {
        Ok(sz) => Ok(sz),
        Err(err) => {
            // Fallback: check if network manager has this stream
            if let Some(ref name) = port_name {
                if let Ok(sz) = state.network.write_data(name, &data) {
                    return Ok(sz);
                }
            }
            Err(err)
        }
    }
}

#[tauri::command(async)]
pub fn set_dtr(
    state: State<'_, AppState>,
    level: bool,
    port_name: Option<String>,
) -> Result<(), String> {
    state.serial.set_dtr(level, port_name.as_deref())
}

#[tauri::command(async)]
pub fn set_rts(
    state: State<'_, AppState>,
    level: bool,
    port_name: Option<String>,
) -> Result<(), String> {
    state.serial.set_rts(level, port_name.as_deref())
}

#[tauri::command(async)]
pub fn get_mcp_bridge_mode(state: State<'_, AppState>) -> Value {
    let enabled = state.serial.is_mcp_control_enabled();
    json!({
        "enabled": enabled,
        "mode": if enabled { "shared" } else { "ui_locked" },
    })
}

#[tauri::command(async)]
pub fn set_mcp_bridge_mode(state: State<'_, AppState>, enabled: bool) -> Value {
    state.serial.set_mcp_control_enabled(enabled)
}

#[tauri::command(async)]
pub fn reconfigure_serial_port(
    state: State<'_, AppState>,
    port_name: Option<String>,
    baudrate: Option<u32>,
    data_bits: Option<u64>,
    stop_bits: Option<f64>,
    parity: Option<String>,
) -> Result<Value, String> {
    state.serial.reconfigure_with_source(
        port_name.as_deref(),
        baudrate,
        data_bits,
        stop_bits,
        parity.as_deref(),
        "ui",
    )
}

fn reset_is_bootloader(seq_type: &str) -> Result<bool, String> {
    match seq_type {
        "normal_reset" => Ok(false),
        "bootloader_reset" => Ok(true),
        _ => Err(format!("Unsupported reset sequence: {seq_type}")),
    }
}

fn rtt_bridge_port(response: &Value) -> Result<u16, String> {
    response.get("tcp_port").and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0)
        .ok_or_else(|| "RTT TCP bridge port must be an integer in 1..65535".into())
}

#[cfg(test)]
mod serial_contract_tests {
    use super::*;
    #[test]
    fn reset_rejects_unknown_action_instead_of_resetting() {
        assert_eq!(reset_is_bootloader("normal_reset").unwrap(), false);
        assert_eq!(reset_is_bootloader("bootloader_reset").unwrap(), true);
        for action in ["", "reset", "NORMAL_RESET", "bootloader_reset "] {
            assert!(reset_is_bootloader(action).is_err());
        }
    }
    #[test]
    fn rtt_port_never_wraps_or_defaults() {
        for value in [json!(0), json!(65536), json!(u64::MAX), json!(-1), json!(1.5), json!("19021"), Value::Null] {
            assert!(rtt_bridge_port(&json!({"tcp_port": value})).is_err());
        }
        assert!(rtt_bridge_port(&json!({})).is_err());
        for port in [1, 19021, 65535] {
            assert_eq!(rtt_bridge_port(&json!({"tcp_port": port})).unwrap(), port);
        }
    }
}

#[tauri::command(async)]
pub fn execute_reset_sequence(
    state: State<'_, AppState>,
    seq_type: String,
    port_name: Option<String>,
) -> Result<(), String> {
    let is_bootloader = reset_is_bootloader(&seq_type)?;
    state.serial.execute_reset(is_bootloader, port_name.as_deref())
}

#[tauri::command(async)]
pub fn get_serial_status(
    state: State<'_, AppState>,
    port_name: Option<String>,
) -> (bool, Option<String>, bool, bool, bool) {
    state.serial.get_status(port_name.as_deref())
}

#[tauri::command(async)]
pub fn list_active_serial_sessions(state: State<'_, AppState>) -> Vec<String> {
    let mut list = state.serial.list_active_sessions();
    let net_list = state.network.list_sessions();
    for n in net_list {
        if n.is_connected && !list.contains(&n.name) {
            list.push(n.name);
        }
    }
    list
}

#[tauri::command(async)]
pub fn set_waveform_source(state: State<'_, AppState>, port_name: Option<String>) {
    state.serial.set_waveform_source(port_name);
}

#[tauri::command(async)]
pub fn get_waveform_source(state: State<'_, AppState>) -> Option<String> {
    state.serial.get_waveform_source()
}

#[tauri::command(async)]
pub fn pyocd_list_probes(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc("list_probes", json!({}))
}

#[tauri::command(async)]
pub fn pyocd_read_registers(
    app: AppHandle,
    state: State<'_, AppState>,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "read_core_registers",
        json!({
            "probe_id": probe_id,
            "target_override": target_override
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_read_memory(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    count: u32,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "read_memory",
        json!({
            "address": address,
            "count": count,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_write_memory(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    value: String,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "write_memory",
        json!({
            "address": address,
            "value": value,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_write_memory_byte(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    value: u8,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "write_memory_byte",
        json!({
            "address": address,
            "value": value,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_dump_memory_to_file(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    count: u32,
    file_path: String,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "dump_memory_to_file",
        json!({
            "address": address,
            "count": count,
            "file_path": file_path,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_load_file_to_memory(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    file_path: String,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "load_file_to_memory",
        json!({
            "address": address,
            "file_path": file_path,
            "probe_id": probe_id,
            "target_override": target_override
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_flash_firmware(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
    target_override: Option<String>,
    probe_id: Option<String>,
    pack_path: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "flash_firmware",
        json!({
            "file_path": file_path,
            "target_override": target_override,
            "probe_id": probe_id,
            "pack_path": pack_path,
            "frequency": frequency,
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_reset_target(
    app: AppHandle,
    state: State<'_, AppState>,
    halt: bool,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "reset_target",
        json!({
            "halt": halt,
            "probe_id": probe_id,
            "target_override": target_override
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_diagnose_hardfault(
    app: AppHandle,
    state: State<'_, AppState>,
    probe_id: Option<String>,
    target_override: Option<String>,
    axf_path: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "diagnose_hardfault",
        json!({
            "probe_id": probe_id,
            "target_override": target_override,
            "axf_path": axf_path
        }),
    )
}

#[tauri::command(async)]
pub fn call_mcp_tool(
    app: AppHandle,
    state: State<'_, AppState>,
    tool_name: String,
    arguments: Value,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_mcp_tool(&tool_name, arguments)
}

#[tauri::command(async)]
pub fn get_system_metrics(state: State<'_, AppState>) -> SystemMetrics {
    let daemon_pid = *state.daemon.child_pid.lock().unwrap();
    state.metrics.collect(daemon_pid)
}

#[tauri::command(async)]
pub fn jscope_parse_axf(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
    filter_keyword: Option<String>,
    max_results: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "parse_axf_symbols",
        json!({
            "file_path": file_path,
            "filter_keyword": filter_keyword,
            "max_results": max_results.unwrap_or(200),
        }),
    )
}

#[tauri::command(async)]
pub fn jscope_start_sampling(
    app: AppHandle,
    state: State<'_, AppState>,
    variables: Value,
    interval_ms: Option<u32>,
    interval_us: Option<u32>,
    swd_frequency_hz: Option<u32>,
    probe_id: Option<String>,
    target_override: Option<String>,
    probe_type: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    let res = state.daemon.call_rpc(
        "start_jscope_sampling",
        json!({
            "variables": variables,
            "interval_ms": interval_ms.unwrap_or(20),
            "interval_us": interval_us,
            "swd_frequency_hz": swd_frequency_hz,
            "probe_id": probe_id,
            "target_override": target_override,
            "probe_type": probe_type,
        }),
    )?;

    let tcp_port = res
        .get("tcp_port")
        .and_then(|p| p.as_u64())
        .ok_or_else(|| "Failed to get JScope TCP port".to_string())? as u16;

    // Open RTT / JScope stream through serial manager so frontend receives serial-rx
    state
        .serial
        .open_rtt(app, "JScope 变量采样", tcp_port)?;

    Ok(res)
}

#[tauri::command(async)]
pub fn jscope_stop_sampling(state: State<'_, AppState>) -> Result<Value, String> {
    let _ = state.serial.close(Some("JScope 变量采样"));
    state.daemon.call_rpc("stop_jscope_sampling", json!({}))
}

#[tauri::command(async)]
pub fn analyze_firmware_resources(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
    chip_flash_size: Option<u64>,
    chip_ram_size: Option<u64>,
    max_symbols_per_module: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "analyze_firmware_resources",
        json!({
            "file_path": file_path,
            "chip_flash_size": chip_flash_size,
            "chip_ram_size": chip_ram_size,
            "max_symbols_per_module": max_symbols_per_module.unwrap_or(25),
        }),
    )
}

#[tauri::command]
pub async fn pick_firmware_file(title: Option<String>) -> Result<Option<String>, String> {
    let dialog_title = title.unwrap_or_else(|| "选择固件目标或 MAP 映射文件 (.map / .axf / .elf / .hex / .bin)".to_string());
    let file = rfd::AsyncFileDialog::new()
        .set_title(&dialog_title)
        .add_filter("固件与映射文件 (*.map, *.axf, *.elf, *.hex, *.bin)", &["map", "axf", "elf", "hex", "bin"])
        .add_filter("Linker MAP 映射文件 (*.map)", &["map"])
        .add_filter("ARM ELF / AXF 可执行文件 (*.axf, *.elf)", &["axf", "elf"])
        .add_filter("所有文件 (*.*)", &["*"])
        .pick_file()
        .await;

    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn pick_multiple_firmware_files(title: Option<String>, filter_type: Option<String>) -> Result<Vec<String>, String> {
    let t = filter_type.unwrap_or_else(|| "all".to_string()).to_lowercase();
    let dialog_title = title.unwrap_or_else(|| "选择要合并的固件文件".to_string());
    let mut builder = rfd::AsyncFileDialog::new().set_title(&dialog_title);

    if t == "hex" {
        builder = builder.add_filter("Intel HEX 固件 (*.hex)", &["hex"]);
    } else if t == "bin" {
        builder = builder.add_filter("原始 BIN 固件 (*.bin)", &["bin"]);
    } else {
        builder = builder
            .add_filter("固件文件 (*.hex, *.bin)", &["hex", "bin"])
            .add_filter("Intel HEX 固件 (*.hex)", &["hex"])
            .add_filter("原始 BIN 固件 (*.bin)", &["bin"]);
    }
    builder = builder.add_filter("所有文件 (*.*)", &["*"]);

    let files = builder.pick_files().await;
    match files {
        Some(list) => Ok(list.into_iter().map(|f| f.path().to_string_lossy().to_string()).collect()),
        None => Ok(Vec::new()),
    }
}

#[tauri::command]
pub async fn pick_save_firmware_file(title: Option<String>, default_name: Option<String>, file_type: Option<String>) -> Result<Option<String>, String> {
    let t = file_type.unwrap_or_else(|| "hex".to_string()).to_lowercase();
    let dialog_title = title.unwrap_or_else(|| "保存合并后的固件文件".to_string());
    let default_file = default_name.unwrap_or_else(|| if t == "bin" { "merged_firmware.bin".to_string() } else { "merged_firmware.hex".to_string() });

    let mut builder = rfd::AsyncFileDialog::new()
        .set_title(&dialog_title)
        .set_file_name(&default_file);

    if t == "bin" {
        builder = builder.add_filter("原始 BIN 固件 (*.bin)", &["bin"]);
    } else {
        builder = builder.add_filter("Intel HEX 固件 (*.hex)", &["hex"]);
    }
    builder = builder.add_filter("所有文件 (*.*)", &["*"]);

    let file = builder.save_file().await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn pick_pack_file(title: Option<String>) -> Result<Option<String>, String> {
    let dialog_title = title.unwrap_or_else(|| "选择 CMSIS-Pack 文件 (*.pack)".to_string());
    let file = rfd::AsyncFileDialog::new()
        .set_title(&dialog_title)
        .add_filter("CMSIS-Pack 芯片描述包 (*.pack)", &["pack"])
        .add_filter("所有文件 (*.*)", &["*"])
        .pick_file()
        .await;

    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command(async)]
pub fn inspect_firmware_file(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
    file_type: Option<String>,
    offset: Option<u64>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "inspect_firmware_file",
        json!({
            "file_path": file_path,
            "file_type": file_type,
            "offset": offset.unwrap_or(0),
        }),
    )
}

#[tauri::command(async)]
pub fn merge_hex_files(
    app: AppHandle,
    state: State<'_, AppState>,
    files: Value,
    output_path: String,
    output_format: Option<String>,
    overlap_strategy: Option<String>,
    pad_byte: Option<u8>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "merge_hex_files",
        json!({
            "files": files,
            "output_path": output_path,
            "output_format": output_format.unwrap_or_else(|| "hex".to_string()),
            "overlap_strategy": overlap_strategy.unwrap_or_else(|| "error".to_string()),
            "pad_byte": pad_byte.unwrap_or(255),
        }),
    )
}

#[tauri::command(async)]
pub fn merge_bin_files(
    app: AppHandle,
    state: State<'_, AppState>,
    files: Value,
    output_path: String,
    output_format: Option<String>,
    pad_byte: Option<u8>,
    overlap_strategy: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "merge_bin_files",
        json!({
            "files": files,
            "output_path": output_path,
            "output_format": output_format.unwrap_or_else(|| "bin".to_string()),
            "pad_byte": pad_byte.unwrap_or(255),
            "overlap_strategy": overlap_strategy.unwrap_or_else(|| "error".to_string()),
        }),
    )
}

#[tauri::command(async)]
pub fn svd_import_pack(
    app: AppHandle,
    state: State<'_, AppState>,
    pack_path: String,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_import_pack",
        json!({
            "pack_path": pack_path,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_get_devices(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc("svd_get_devices", json!({}))
}

#[tauri::command(async)]
pub fn svd_get_peripherals(
    app: AppHandle,
    state: State<'_, AppState>,
    device_name: String,
    custom_svd_path: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_get_peripherals",
        json!({
            "device_name": device_name,
            "custom_svd_path": custom_svd_path,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_get_registers(
    app: AppHandle,
    state: State<'_, AppState>,
    device_name: String,
    peripheral_name: String,
    custom_svd_path: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_get_registers",
        json!({
            "device_name": device_name,
            "peripheral_name": peripheral_name,
            "custom_svd_path": custom_svd_path,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_read_register(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_read_register",
        json!({
            "address": address,
            "probe_id": probe_id,
            "target_override": target_override,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_read_all_registers(
    app: AppHandle,
    state: State<'_, AppState>,
    addresses: Vec<String>,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_read_all_registers",
        json!({
            "addresses": addresses,
            "probe_id": probe_id,
            "target_override": target_override,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_write_register(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    value: u32,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_write_register",
        json!({
            "address": address,
            "value": value,
            "probe_id": probe_id,
            "target_override": target_override,
        }),
    )
}

#[tauri::command(async)]
pub fn svd_write_field(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    bit_offset: u32,
    bit_width: u32,
    field_value: u32,
    probe_id: Option<String>,
    target_override: Option<String>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "svd_write_field",
        json!({
            "address": address,
            "bit_offset": bit_offset,
            "bit_width": bit_width,
            "field_value": field_value,
            "probe_id": probe_id,
            "target_override": target_override,
        }),
    )
}

#[tauri::command(async)]
pub fn set_waveform_protocol(
    state: State<'_, AppState>,
    config_json: String,
) -> Result<(), String> {
    state.serial.set_protocol_config(&config_json)
}

#[tauri::command(async)]
pub fn clear_waveform_protocol(
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.serial.clear_protocol();
    Ok(())
}

#[tauri::command(async)]
pub fn compute_checksum(
    data: Vec<u8>,
    algo: String,
) -> Result<Vec<u8>, String> {
    Ok(crate::hardware::checksum::append_checksum_by_algo(&data, &algo))
}

#[tauri::command(async)]
pub fn modbus_build_request(
    slave_id: u8,
    func_code: u8,
    start_addr: u16,
    count_or_val: u16,
    extra_values: Option<Vec<u16>>,
) -> Result<Vec<u8>, String> {
    Ok(crate::hardware::modbus::build_modbus_request(
        slave_id,
        func_code,
        start_addr,
        count_or_val,
        extra_values.as_deref(),
    ))
}

#[tauri::command(async)]
pub fn modbus_parse_response(
    port: String,
    start_addr: u16,
    frame: Vec<u8>,
) -> Result<crate::hardware::modbus::ModbusResponsePayload, String> {
    crate::hardware::modbus::parse_modbus_response(&port, start_addr, &frame)
}

#[tauri::command(async)]
pub fn dsp_measure_waveform(
    samples: Vec<f64>,
    sample_rate_hz: f64,
) -> Result<crate::hardware::dsp::WaveformMeasurements, String> {
    Ok(crate::hardware::dsp::measure_waveform(&samples, sample_rate_hz))
}

#[tauri::command(async)]
pub fn dsp_compute_fft(
    samples: Vec<f64>,
    sample_rate_hz: f64,
    fft_size: usize,
    window_type: String,
) -> Result<crate::hardware::dsp::FftAnalysisResult, String> {
    Ok(crate::hardware::dsp::compute_fft_spectrum(&samples, sample_rate_hz, fft_size, &window_type))
}

#[tauri::command(async)]
pub fn start_network_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    mode: String,
    host: String,
    port: u16,
) -> Result<(), String> {
    let net_mode = match mode.to_lowercase().as_str() {
        "tcp_client" | "tcpclient" | "client" => NetworkMode::TcpClient,
        "tcp_server" | "tcpserver" | "server" => NetworkMode::TcpServer,
        "udp" | "udp_socket" => NetworkMode::UdpSocket,
        _ => return Err(format!("Unsupported network mode: {}", mode)),
    };
    state.network.start_stream(app, name, net_mode, host, port)
}

#[tauri::command(async)]
pub fn stop_network_stream(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<(), String> {
    state.network.stop_stream_and_notify(&app, &name);
    Ok(())
}

#[tauri::command(async)]
pub fn list_network_streams(
    state: State<'_, AppState>,
) -> Result<Vec<NetworkStreamInfo>, String> {
    Ok(state.network.list_sessions())
}

#[tauri::command(async)]
pub fn send_network_data(
    state: State<'_, AppState>,
    name: String,
    data: Vec<u8>,
) -> Result<usize, String> {
    state.network.write_data(&name, &data)
}

#[tauri::command(async)]
pub fn pyocd_detect_rtos(
    app: AppHandle,
    state: State<'_, AppState>,
    elf_path: String,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "detect_rtos_kernel",
        json!({
            "elf_path": elf_path,
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_capture_framebuffer(
    app: AppHandle,
    state: State<'_, AppState>,
    address: String,
    width: u32,
    height: u32,
    pixel_format: String,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "capture_lcd_framebuffer",
        json!({
            "address": address,
            "width": width,
            "height": height,
            "pixel_format": pixel_format,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn parse_firmware_functions(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
    filter_keyword: Option<String>,
    max_results: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "parse_firmware_functions",
        json!({
            "file_path": file_path,
            "filter_keyword": filter_keyword,
            "max_results": max_results.unwrap_or(500),
        }),
    )
}

#[tauri::command(async)]
pub fn detect_lcd_framebuffer_symbol(
    app: AppHandle,
    state: State<'_, AppState>,
    file_path: String,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "detect_lcd_framebuffer_symbol",
        json!({
            "file_path": file_path,
        }),
    )
}

#[tauri::command(async)]
pub fn pyocd_sample_pc_trace(
    app: AppHandle,
    state: State<'_, AppState>,
    count: u32,
    trace_caller: bool,
    probe_id: Option<String>,
    target_override: Option<String>,
    frequency: Option<u32>,
) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc(
        "sample_pc_trace",
        json!({
            "count": count,
            "trace_caller": trace_caller,
            "probe_id": probe_id,
            "target_override": target_override,
            "frequency": frequency
        }),
    )
}

#[tauri::command(async)]
pub fn modbus_build_ascii_request(
    slave_id: u8,
    func_code: u8,
    start_addr: u16,
    count_or_val: u16,
    extra_values: Option<Vec<u16>>,
) -> Result<Vec<u8>, String> {
    Ok(crate::hardware::modbus::build_modbus_ascii_request(
        slave_id,
        func_code,
        start_addr,
        count_or_val,
        extra_values.as_deref(),
    ))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModbusSlaveProcessResult {
    pub response_bytes: Option<Vec<u8>>,
    pub updated_holding_registers: std::collections::HashMap<u16, u16>,
    pub updated_coils: std::collections::HashMap<u16, bool>,
    pub handled_func: Option<u8>,
    pub log_desc: Option<String>,
}

#[tauri::command(async)]
pub fn modbus_slave_handle_request(
    slave_id: u8,
    frame: Vec<u8>,
    holding_registers: std::collections::HashMap<u16, u16>,
    input_registers: std::collections::HashMap<u16, u16>,
    coils: std::collections::HashMap<u16, bool>,
    discrete_inputs: std::collections::HashMap<u16, bool>,
) -> Result<ModbusSlaveProcessResult, String> {
    if frame.is_empty() {
        return Ok(ModbusSlaveProcessResult {
            response_bytes: None,
            updated_holding_registers: holding_registers,
            updated_coils: coils,
            handled_func: None,
            log_desc: None,
        });
    }

    let is_ascii = frame[0] == b':';
    let pdu = if is_ascii {
        crate::hardware::modbus::decode_modbus_ascii(&frame)?
    } else {
        if frame.len() < 3 {
            return Err("帧长度不足 3 字节".to_string());
        }
        if !crate::hardware::checksum::validate_modbus_crc(&frame) {
            return Err("Modbus CRC16 校验失败".to_string());
        }
        frame[..frame.len() - 2].to_vec()
    };

    if pdu.len() < 2 {
        return Ok(ModbusSlaveProcessResult {
            response_bytes: None,
            updated_holding_registers: holding_registers,
            updated_coils: coils,
            handled_func: None,
            log_desc: None,
        });
    }

    let dev_id = pdu[0];
    if dev_id != slave_id && dev_id != 0 {
        // Not addressed to this slave
        return Ok(ModbusSlaveProcessResult {
            response_bytes: None,
            updated_holding_registers: holding_registers,
            updated_coils: coils,
            handled_func: None,
            log_desc: None,
        });
    }

    let func = pdu[1];
    let slave = crate::hardware::modbus::ModbusSlaveStorage::new(slave_id);
    {
        let mut hr = slave.holding_registers.lock().unwrap();
        *hr = holding_registers;
        let mut ir = slave.input_registers.lock().unwrap();
        *ir = input_registers;
        let mut cl = slave.coils.lock().unwrap();
        *cl = coils;
        let mut di = slave.discrete_inputs.lock().unwrap();
        *di = discrete_inputs;
    }

    let resp = slave.handle_request(&pdu, is_ascii);
    let updated_holding = slave.holding_registers.lock().unwrap().clone();
    let updated_coils = slave.coils.lock().unwrap().clone();

    let desc = match func {
        0x01 => "从机响应 0x01: 读取线圈 (Coils)".to_string(),
        0x02 => "从机响应 0x02: 读取离散输入 (Discrete Inputs)".to_string(),
        0x03 => "从机响应 0x03: 读取保持寄存器 (Holding Regs)".to_string(),
        0x04 => "从机响应 0x04: 读取输入寄存器 (Input Regs)".to_string(),
        0x05 => "从机执行 0x05: 写入单线圈并应答".to_string(),
        0x06 => "从机执行 0x06: 写入单寄存器并应答".to_string(),
        0x0F => "从机执行 0x0F: 批量写入线圈并应答".to_string(),
        0x10 => "从机执行 0x10: 批量写入寄存器并应答".to_string(),
        _ => format!("从机返回 0x{:02X} 异常 (非法功能码)", func),
    };

    Ok(ModbusSlaveProcessResult {
        response_bytes: resp,
        updated_holding_registers: updated_holding,
        updated_coils: updated_coils,
        handled_func: Some(func),
        log_desc: Some(desc),
    })
}

#[tauri::command]
pub async fn ing_pick_ini_file(starting_dir: Option<String>) -> Result<Option<String>, String> {
    let mut builder = rfd::AsyncFileDialog::new()
        .set_title("选择 INGChips 固件烧录方案 (.ini)")
        .add_filter("INGChips 方案配置 (*.ini)", &["ini"])
        .add_filter("所有文件 (*.*)", &["*"]);

    if let Some(dir) = starting_dir {
        if !dir.is_empty() {
            builder = builder.set_directory(std::path::Path::new(&dir));
        }
    }

    let file = builder.pick_file().await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn ing_pick_firmware_file(starting_dir: Option<String>) -> Result<Option<String>, String> {
    let mut builder = rfd::AsyncFileDialog::new()
        .set_title("选择烧录固件文件 (.bin / .hex)")
        .add_filter("固件文件 (*.bin, *.hex)", &["bin", "hex"])
        .add_filter("原始 BIN 固件 (*.bin)", &["bin"])
        .add_filter("Intel HEX 固件 (*.hex)", &["hex"])
        .add_filter("所有文件 (*.*)", &["*"]);

    if let Some(dir) = starting_dir {
        if !dir.is_empty() {
            builder = builder.set_directory(std::path::Path::new(&dir));
        }
    }

    let file = builder.pick_file().await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command(async)]
pub fn ing_parse_ini(ini_path: String) -> Result<crate::hardware::ing_flasher::IngIniConfig, String> {
    crate::hardware::ing_flasher::parse_ini_file(&ini_path)
}

#[tauri::command]
pub async fn ing_start_flash(
    app: AppHandle,
    state: State<'_, AppState>,
    request: crate::hardware::ing_flasher::IngFlashRequest,
) -> Result<(), String> {
    use crate::hardware::ing_flasher::{FLASH_BUSY, FLASH_CANCEL, FlashPermit};
    use std::sync::atomic::Ordering;
    if FLASH_BUSY.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err("已有烧录任务在运行，请等待完成或取消".into());
    }
    let permit = FlashPermit;
    *crate::hardware::ing_flasher::FLASH_JOB.lock().unwrap() = Some(request.job_id.clone());
    *crate::hardware::ing_flasher::FLASH_PORT.lock().unwrap() =
        Some(crate::hardware::serial_manager::normalize_port_key(&request.port_name));
    FLASH_CANCEL.store(false, Ordering::SeqCst);
    // Check if the port was actively opened in the serial terminal; if so, pause it and record its baud rate
    let previous_baud = state.serial.pause_for_flashing(&app, &request.port_name);
    let serial_manager = Arc::clone(&state.serial);

    // Spawn background flashing thread
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        crate::hardware::ing_flasher::run_flash_task(app_clone, request, serial_manager, previous_baud)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command(async)]
pub fn ing_cancel_flash(job_id: String) -> Result<(), String> {
    let active_job = crate::hardware::ing_flasher::FLASH_JOB.lock().unwrap();
    if active_job.as_deref() != Some(job_id.as_str()) {
        return Err("烧录任务已结束或不属于当前操作".into());
    }
    crate::hardware::ing_flasher::FLASH_CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(active_job);
    Ok(())
}

#[tauri::command(async)]
pub fn read_local_binary_file(file_path: String) -> Result<Vec<u8>, String> {
    std::fs::read(&file_path).map_err(|e| format!("读取文件失败 ({}): {}", file_path, e))
}

#[tauri::command(async)]
pub fn read_memory_image(app: AppHandle, state: State<'_, AppState>, file_path: String, address: String, count: u32) -> Result<Value, String> {
    state.daemon.ensure_started(&app)?;
    state.daemon.call_rpc("read_memory_image", json!({"file_path": file_path, "address": address, "count": count}))
}

#[tauri::command(async)]
pub fn save_bytes_to_file(file_path: String, data: Vec<u8>) -> Result<(), String> {
    std::fs::write(&file_path, &data).map_err(|e| format!("写入文件失败 ({}): {}", file_path, e))
}

#[tauri::command(async)]
pub fn append_bytes_to_file(file_path: String, data: Vec<u8>) -> Result<u64, String> {
    use std::fs::OpenOptions;
    use std::io::Write;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file_path)
        .map_err(|e| format!("打开/创建文件失败 ({}): {}", file_path, e))?;
    file.write_all(&data).map_err(|e| format!("追加写入失败: {}", e))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    Ok(metadata.len())
}

#[tauri::command]
pub async fn pick_save_trace_file(default_name: Option<String>) -> Result<Option<String>, String> {
    let name = default_name.unwrap_or_else(|| {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("hil_trace_{}.hiltrace", timestamp)
    });
    let file = rfd::AsyncFileDialog::new()
        .set_title("选择 PC Trace 离线日志保存路径")
        .set_file_name(&name)
        .add_filter("HIL PC Trace 文件 (*.hiltrace)", &["hiltrace"])
        .add_filter("所有文件 (*.*)", &["*"])
        .save_file()
        .await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn pick_open_trace_file() -> Result<Option<String>, String> {
    let file = rfd::AsyncFileDialog::new()
        .set_title("选择加载 HIL PC Trace 日志文件 (*.hiltrace)")
        .add_filter("HIL PC Trace 文件 (*.hiltrace)", &["hiltrace"])
        .add_filter("所有文件 (*.*)", &["*"])
        .pick_file()
        .await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[cfg(target_os = "windows")]
mod win_mem {
    pub type HANDLE = *mut std::ffi::c_void;
    pub type BOOL = i32;

    #[link(name = "psapi")]
    extern "system" {
        pub fn EmptyWorkingSet(hProcess: HANDLE) -> BOOL;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> HANDLE;
        pub fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> HANDLE;
        pub fn CloseHandle(hObject: HANDLE) -> BOOL;
    }
}

/// Trims unused working set memory of host process and all child WebView2 processes.
#[tauri::command(async)]
pub fn trim_system_memory() -> Result<u64, String> {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let my_pid_u32 = std::process::id();

    #[cfg(target_os = "windows")]
    unsafe {
        use win_mem::*;
        let cur = GetCurrentProcess();
        EmptyWorkingSet(cur);

        for (pid, proc_) in sys.processes() {
            if let Some(ppid) = proc_.parent() {
                if ppid.as_u32() == my_pid_u32 {
                    // PROCESS_SET_QUOTA (0x0100) | PROCESS_QUERY_INFORMATION (0x0400) = 0x0500
                    let h = OpenProcess(0x0500, 0, pid.as_u32());
                    if !h.is_null() {
                        EmptyWorkingSet(h);
                        CloseHandle(h);
                    }
                }
            }
        }
    }

    let my_pid = sysinfo::Pid::from_u32(my_pid_u32);
    let mem = sys.process(my_pid).map(|p| p.memory()).unwrap_or(0);
    Ok(mem)
}

#[tauri::command]
pub fn open_release_page(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(
            "https://github.com/ZenghuiJIA/ingchips_debug_tools/releases",
            None::<&str>,
        )
        .map_err(|e| format!("打开 GitHub 发布页失败: {}", e))
}

fn update_install_block_reason(state: &AppState) -> Option<String> {
    if crate::hardware::ing_flasher::FLASH_JOB
        .lock()
        .unwrap()
        .is_some()
    {
        return Some("正在执行 ING 串口烧录，请等待烧录完成后再安装更新".into());
    }
    if state.daemon.is_busy() {
        return Some("硬件调试或固件烧录任务正在执行，请等待完成后再安装更新".into());
    }
    None
}

#[tauri::command]
pub fn check_update_install_guard(state: State<'_, AppState>) -> Result<Option<String>, String> {
    Ok(update_install_block_reason(&state))
}

#[tauri::command(async)]
pub fn prepare_for_update(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(reason) = update_install_block_reason(&state) {
        return Err(reason);
    }
    crate::hardware::desktop_bridge::DesktopBridgeServer::stop();
    let _ = state.serial.close(None);
    state.network.stop_all();
    state.daemon.stop();
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}

#[cfg(test)]
mod update_guard_tests {
    use super::*;

    #[test]
    fn update_guard_blocks_during_active_ing_flash_and_clears_afterward() {
        let serial = Arc::new(SerialManager::new());
        let state = AppState {
            network: Arc::new(crate::hardware::network_manager::NetworkManager::new(
                Arc::clone(&serial.protocol_engine),
                Arc::clone(&serial.waveform_source),
            )),
            serial,
            daemon: Arc::new(DaemonManager::new()),
            metrics: Arc::new(crate::system_metrics::MetricsCollector::new()),
        };
        assert_eq!(update_install_block_reason(&state), None);
        *crate::hardware::ing_flasher::FLASH_JOB.lock().unwrap() = Some("job-update-guard".into());
        let blocked = update_install_block_reason(&state);
        *crate::hardware::ing_flasher::FLASH_JOB.lock().unwrap() = None;
        assert!(blocked.is_some());
        assert_eq!(update_install_block_reason(&state), None);
    }
}





