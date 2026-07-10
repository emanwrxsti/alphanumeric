use alphanumeric::standard::{basic_auth_header, StandardConfig};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use reqwest::Client;
use ring::constant_time::verify_slices_are_equal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

#[derive(Clone)]
struct RpcState {
    auth_header: Arc<String>,
    stats_url: Arc<String>,
    explorer_url: Arc<String>,
    client: Client,
    shutdown: Arc<AtomicBool>,
    started: Instant,
}

#[derive(Debug, Deserialize)]
struct RpcRequest {
    #[serde(default = "default_jsonrpc")]
    jsonrpc: String,
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

fn default_jsonrpc() -> String {
    "2.0".to_string()
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("alphanumericd: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let config = StandardConfig::load(&args)?;
    fs::create_dir_all(&config.datadir)?;

    let (rpc_user, rpc_password) = config.rpc_credentials()?;
    let auth_header = basic_auth_header(&rpc_user, &rpc_password);
    let rpc_addr = SocketAddr::new(config.rpc_bind, config.rpc_port);
    let listener = std::net::TcpListener::bind(rpc_addr).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot bind RPC server to {rpc_addr}: {error}"),
        )
    })?;
    listener.set_nonblocking(true)?;

    let node_binary = find_node_binary()?;
    let mut child = spawn_node(&config, &node_binary)?;
    let child_pid = child
        .id()
        .ok_or_else(|| io::Error::other("node child process has no PID"))?;
    write_pid_file(&config.pid_file(), std::process::id())?;

    let state = RpcState {
        auth_header: Arc::new(auth_header),
        stats_url: Arc::new(config.stats_url()),
        explorer_url: Arc::new(config.explorer_url()),
        client: Client::builder().timeout(Duration::from_secs(15)).build()?,
        shutdown: Arc::new(AtomicBool::new(false)),
        started: Instant::now(),
    };

    let app = Router::new()
        .route("/", post(rpc_handler))
        .with_state(state.clone());
    let (rpc_stop_tx, rpc_stop_rx) = oneshot::channel::<()>();
    let server = axum::Server::from_tcp(listener)?
        .serve(app.into_make_service())
        .with_graceful_shutdown(async {
            let _ = rpc_stop_rx.await;
        });
    let rpc_task = tokio::spawn(server);

    println!("Alphanumeric daemon started");
    println!("  data directory: {}", config.datadir.display());
    println!("  node process:   {} (pid {})", node_binary.display(), child_pid);
    println!("  P2P:            {}:{}", config.bind, config.port);
    println!("  RPC:            http://{}", rpc_addr);

    let wait_result = wait_for_exit(&mut child, &state.shutdown).await;
    let _ = rpc_stop_tx.send(());
    match rpc_task.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("RPC server stopped with error: {error}"),
        Err(error) => eprintln!("RPC server task failed: {error}"),
    }
    let _ = fs::remove_file(config.pid_file());
    wait_result
}

fn find_node_binary() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("ALPHANUMERIC_NODE_BINARY") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "ALPHANUMERIC_NODE_BINARY does not point to a file: {}",
                path.display()
            ),
        ));
    }

    let current = env::current_exe()?;
    let directory = current
        .parent()
        .ok_or_else(|| io::Error::other("cannot resolve executable directory"))?;
    #[cfg(windows)]
    let candidate = directory.join("alphanumeric.exe");
    #[cfg(not(windows))]
    let candidate = directory.join("alphanumeric");
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "node binary not found at {}; build all binaries with `cargo build --release`",
                candidate.display()
            ),
        ))
    }
}

fn spawn_node(config: &StandardConfig, node_binary: &Path) -> io::Result<Child> {
    let mut command = Command::new(node_binary);
    command
        .current_dir(&config.datadir)
        .envs(config.child_environment())
        .stdin(Stdio::null());

    if config.print_to_console {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    } else {
        let stdout = OpenOptions::new()
            .create(true)
            .append(true)
            .open(config.debug_log())?;
        let stderr = stdout.try_clone()?;
        command
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
    }
    command.spawn()
}

fn write_pid_file(path: &Path, pid: u32) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)?;
    writeln!(file, "{pid}")?;
    file.sync_all()
}

async fn wait_for_exit(
    child: &mut Child,
    shutdown: &Arc<AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => {
                signal?;
                shutdown.store(true, Ordering::Release);
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }

        if let Some(status) = child.try_wait()? {
            if !status.success() && !shutdown.load(Ordering::Acquire) {
                return Err(format!("node process exited unexpectedly with {status}").into());
            }
            return Ok(());
        }

        if shutdown.load(Ordering::Acquire) {
            request_child_shutdown(child.id()).await;
            match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
                Ok(result) => {
                    result?;
                    return Ok(());
                }
                Err(_) => {
                    eprintln!("node did not stop within 30 seconds; terminating it");
                    child.kill().await?;
                    let _ = child.wait().await;
                    return Ok(());
                }
            }
        }
    }
}

async fn request_child_shutdown(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(unix)]
    {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T"])
            .status()
            .await;
    }
}

async fn rpc_handler(
    State(state): State<RpcState>,
    headers: HeaderMap,
    Json(request): Json<RpcRequest>,
) -> (StatusCode, Json<Value>) {
    let authorized = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            verify_slices_are_equal(value.as_bytes(), state.auth_header.as_bytes()).is_ok()
        })
        .unwrap_or(false);
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(rpc_error(request.id, -32600, "Unauthorized")),
        );
    }
    if request.jsonrpc != "2.0" {
        return (
            StatusCode::BAD_REQUEST,
            Json(rpc_error(request.id, -32600, "jsonrpc must be 2.0")),
        );
    }

    match dispatch_rpc(&state, &request.method.to_ascii_lowercase(), &request.params).await {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({"jsonrpc": "2.0", "result": result, "error": null, "id": request.id})),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(rpc_error(request.id, error.code, &error.message)),
        ),
    }
}

struct RpcFailure {
    code: i64,
    message: String,
}

impl RpcFailure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "result": null,
        "error": {"code": code, "message": message},
        "id": id,
    })
}

async fn dispatch_rpc(
    state: &RpcState,
    method: &str,
    params: &Value,
) -> Result<Value, RpcFailure> {
    match method {
        "help" => Ok(help_result()),
        "stop" => {
            state.shutdown.store(true, Ordering::Release);
            Ok(Value::String("Alphanumeric server stopping".into()))
        }
        "uptime" => Ok(json!(state.started.elapsed().as_secs())),
        "getblockchaininfo" => get_blockchain_info(state).await,
        "getnetworkinfo" => get_network_info(state).await,
        "getconnectioncount" => {
            let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
            Ok(stats.get("peers").cloned().unwrap_or(json!(0)))
        }
        "getblockcount" => {
            let status = explorer_status(state).await?;
            required_field(&status, "height")
        }
        "getbestblockhash" => {
            let status = explorer_status(state).await?;
            required_field(&status, "tip_hash")
        }
        "getblockhash" => {
            let height = param_u32(params, 0, "height")?;
            let block = explorer_block(state, height).await?;
            required_field(&block, "hash")
        }
        "getblock" => {
            let height = param_u32(params, 0, "height")?;
            explorer_block(state, height).await
        }
        "getblockheader" => {
            let height = param_u32(params, 0, "height")?;
            let block = explorer_block(state, height).await?;
            Ok(block_header(block))
        }
        "getdifficulty" => {
            let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
            required_field(&stats, "difficulty")
        }
        "getnetworkhashps" => {
            let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
            let ths = stats
                .get("hashrate_ths")
                .and_then(Value::as_f64)
                .ok_or_else(|| RpcFailure::new(-28, "hashrate unavailable"))?;
            Ok(json!(ths * 1_000_000_000_000.0))
        }
        "getmininginfo" => get_mining_info(state).await,
        "getbalance" => {
            let address = param_string(params, 0, "address")?;
            let account = explorer_address(state, &address).await?;
            required_field(&account, "balance")
        }
        "getaddressinfo" => {
            let address = param_string(params, 0, "address")?;
            explorer_address(state, &address).await
        }
        "gettransactionat" => {
            let height = param_u32(params, 0, "height")?;
            let position = param_u32(params, 1, "position")?;
            get_json(
                state,
                &format!("{}/explorer/tx/{height}/{position}", state.explorer_url),
            )
            .await
        }
        "getsupplyinfo" => {
            get_json(state, &format!("{}/explorer/supply", state.explorer_url)).await
        }
        "submittransaction" => {
            let tx = param_value(params, 0, "signed transaction")?;
            let tx = match tx {
                Value::String(encoded) => serde_json::from_str(&encoded)
                    .map_err(|error| RpcFailure::new(-32602, format!("invalid transaction JSON: {error}")))?,
                value => value,
            };
            post_json(
                state,
                &format!("{}/explorer/submit-tx", state.explorer_url),
                &tx,
            )
            .await
        }
        _ => Err(RpcFailure::new(
            -32601,
            format!("Method not found: {method}"),
        )),
    }
}

async fn explorer_status(state: &RpcState) -> Result<Value, RpcFailure> {
    get_json(
        state,
        &format!("{}/explorer/status", state.explorer_url),
    )
    .await
}

async fn explorer_block(state: &RpcState, height: u32) -> Result<Value, RpcFailure> {
    get_json(
        state,
        &format!("{}/explorer/block/{height}", state.explorer_url),
    )
    .await
}

async fn explorer_address(state: &RpcState, address: &str) -> Result<Value, RpcFailure> {
    let encoded = percent_encode_path(address);
    get_json(
        state,
        &format!("{}/explorer/address/{encoded}", state.explorer_url),
    )
    .await
}

async fn get_blockchain_info(state: &RpcState) -> Result<Value, RpcFailure> {
    let status = explorer_status(state).await?;
    let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
    let blocks = status.get("height").cloned().unwrap_or(json!(0));
    Ok(json!({
        "chain": "main",
        "blocks": blocks,
        "headers": blocks,
        "bestblockhash": status.get("tip_hash").cloned().unwrap_or(Value::Null),
        "difficulty": stats.get("difficulty").cloned().unwrap_or(Value::Null),
        "network_id": status.get("network_id").cloned().unwrap_or(Value::Null),
        "verificationprogress": 1.0,
        "initialblockdownload": false,
        "pruned": false,
        "version": status.get("version").cloned().unwrap_or(Value::Null),
    }))
}

async fn get_network_info(state: &RpcState) -> Result<Value, RpcFailure> {
    let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
    let version = stats
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "subversion": format!("/Alphanumeric:{version}/"),
        "protocolversion": 3,
        "networkactive": true,
        "connections": stats.get("peers").cloned().unwrap_or(json!(0)),
        "timeoffset": 0,
        "network_id": stats.get("network_id").cloned().unwrap_or(Value::Null),
        "relayfee": 0.000563063063,
    }))
}

async fn get_mining_info(state: &RpcState) -> Result<Value, RpcFailure> {
    let stats = get_json(state, &format!("{}/stats", state.stats_url)).await?;
    let ths = stats
        .get("hashrate_ths")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Ok(json!({
        "blocks": stats.get("height").cloned().unwrap_or(json!(0)),
        "difficulty": stats.get("difficulty").cloned().unwrap_or(Value::Null),
        "networkhashps": ths * 1_000_000_000_000.0,
        "chain": "main",
    }))
}

async fn get_json(state: &RpcState, url: &str) -> Result<Value, RpcFailure> {
    let response = state.client.get(url).send().await.map_err(|error| {
        RpcFailure::new(-28, format!("node backend unavailable at {url}: {error}"))
    })?;
    decode_backend_response(response).await
}

async fn post_json(state: &RpcState, url: &str, body: &Value) -> Result<Value, RpcFailure> {
    let response = state
        .client
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|error| RpcFailure::new(-28, format!("node backend unavailable: {error}")))?;
    decode_backend_response(response).await
}

async fn decode_backend_response(response: reqwest::Response) -> Result<Value, RpcFailure> {
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|error| RpcFailure::new(-28, format!("invalid node backend response: {error}")))?;
    if !status.is_success() {
        let message = body
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("node backend returned HTTP {status}"));
        return Err(RpcFailure::new(-5, message));
    }
    Ok(body)
}

fn required_field(value: &Value, field: &str) -> Result<Value, RpcFailure> {
    value
        .get(field)
        .filter(|value| !value.is_null())
        .cloned()
        .ok_or_else(|| RpcFailure::new(-28, format!("node backend omitted {field}")))
}

fn params_array(params: &Value) -> Result<&[Value], RpcFailure> {
    match params {
        Value::Null => Ok(&[]),
        Value::Array(values) => Ok(values.as_slice()),
        _ => Err(RpcFailure::new(-32602, "params must be an array")),
    }
}

fn param_value(params: &Value, index: usize, name: &str) -> Result<Value, RpcFailure> {
    params_array(params)?
        .get(index)
        .cloned()
        .ok_or_else(|| RpcFailure::new(-32602, format!("missing parameter: {name}")))
}

fn param_string(params: &Value, index: usize, name: &str) -> Result<String, RpcFailure> {
    let value = param_value(params, index, name)?;
    match value {
        Value::String(value) if !value.is_empty() => Ok(value),
        _ => Err(RpcFailure::new(
            -32602,
            format!("{name} must be a non-empty string"),
        )),
    }
}

fn param_u32(params: &Value, index: usize, name: &str) -> Result<u32, RpcFailure> {
    let value = param_value(params, index, name)?;
    let parsed = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.parse::<u64>().ok(),
        _ => None,
    };
    parsed
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| RpcFailure::new(-32602, format!("{name} must be a uint32")))
}

fn block_header(mut block: Value) -> Value {
    if let Value::Object(object) = &mut block {
        object.remove("transactions");
    }
    block
}

fn help_result() -> Value {
    Value::Array(
        [
            "getblockchaininfo",
            "getnetworkinfo",
            "getconnectioncount",
            "getblockcount",
            "getbestblockhash",
            "getblockhash height",
            "getblock height",
            "getblockheader height",
            "getdifficulty",
            "getnetworkhashps",
            "getmininginfo",
            "getbalance address",
            "getaddressinfo address",
            "gettransactionat height position",
            "getsupplyinfo",
            "submittransaction signed_transaction_json",
            "uptime",
            "stop",
        ]
        .iter()
        .map(|command| Value::String((*command).to_string()))
        .collect(),
    )
}

fn percent_encode_path(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_transactions_from_block_header() {
        let header = block_header(json!({"height": 2, "transactions": [1, 2]}));
        assert!(header.get("transactions").is_none());
        assert_eq!(header["height"], 2);
    }

    #[test]
    fn encodes_path_segments() {
        assert_eq!(percent_encode_path("a/b"), "a%2Fb");
    }
}
