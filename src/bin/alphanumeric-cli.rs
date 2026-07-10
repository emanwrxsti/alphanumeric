use alphanumeric::standard::{basic_auth_header, StandardConfig};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use std::env;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let config = StandardConfig::load(&args)?;
    let command_args = positional_args(&args);

    if command_args.is_empty() {
        print_usage();
        return Ok(());
    }

    let method = command_args[0].to_ascii_lowercase();
    if matches!(method.as_str(), "-h" | "--help") {
        print_usage();
        return Ok(());
    }

    let params = command_args[1..]
        .iter()
        .map(|value| parse_param(value))
        .collect::<Vec<_>>();
    let (user, password) = config.rpc_credentials()?;
    let authorization = basic_auth_header(&user, &password);
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });

    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?
        .post(config.rpc_url())
        .header(AUTHORIZATION, authorization)
        .header(CONTENT_TYPE, "application/json")
        .json(&request)
        .send()
        .await
        .map_err(|error| {
            format!(
                "could not connect to alphanumericd at {}: {}",
                config.rpc_url(),
                error
            )
        })?;

    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|error| format!("invalid RPC response ({status}): {error}"))?;

    if let Some(error) = body.get("error").filter(|value| !value.is_null()) {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown RPC error");
        return Err(format!("RPC error {code}: {message}").into());
    }

    print_result(body.get("result").unwrap_or(&Value::Null))?;
    Ok(())
}

fn positional_args(args: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut index = 1usize;
    while index < args.len() {
        let arg = &args[index];
        if arg.starts_with('-') {
            let key = arg
                .trim_start_matches('-')
                .split_once('=')
                .map(|(key, _)| key)
                .unwrap_or_else(|| arg.trim_start_matches('-'))
                .to_ascii_lowercase();
            if !arg.contains('=') && matches!(key.as_str(), "datadir" | "conf") {
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        result.push(arg.clone());
        index += 1;
    }
    result
}

fn parse_param(value: &str) -> Value {
    serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_string()))
}

fn print_result(value: &Value) -> Result<(), serde_json::Error> {
    match value {
        Value::Null => {}
        Value::String(text) => println!("{text}"),
        Value::Bool(flag) => println!("{flag}"),
        Value::Number(number) => println!("{number}"),
        _ => println!("{}", serde_json::to_string_pretty(value)?),
    }
    Ok(())
}

fn print_usage() {
    println!(
        "Alphanumeric RPC client\n\n\
Usage:\n  alphanumeric-cli [options] <command> [params...]\n\n\
Options:\n  -datadir=<path>   Data directory\n  -conf=<path>      Configuration file\n\n\
Common commands:\n  help\n  getblockchaininfo\n  getnetworkinfo\n  getblockcount\n  getbestblockhash\n  getblockhash <height>\n  getblock <height>\n  getblockheader <height>\n  getdifficulty\n  getnetworkhashps\n  getmininginfo\n  getconnectioncount\n  getbalance <address>\n  getaddressinfo <address>\n  gettransactionat <height> <position>\n  getsupplyinfo\n  submittransaction '<signed transaction JSON>'\n  uptime\n  stop"
    );
}
