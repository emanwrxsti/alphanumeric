use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

use alphanumeric::a9::blockchain::{
    Block, Blockchain, Transaction, FEE_PERCENTAGE, MAX_TARGET_BYTES, NETWORK_FEE,
};
use alphanumeric::a9::node::Node;
use alphanumeric::a9::wallet::Wallet;

const RPC_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_RPC_BIND: &str = "127.0.0.1";
const DEFAULT_RPC_PORT: u16 = 7180;

#[derive(Clone)]
pub struct PoolRpcState {
    blockchain: Arc<RwLock<Blockchain>>,
    node: Arc<Node>,
    default_miner_address: Option<String>,
    default_wallet: Option<Wallet>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcErrorBody {
    code: i64,
    message: String,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcErrorBody>,
}

#[derive(Debug, Deserialize)]
struct SubmitBlockRequest {
    #[serde(alias = "templateId", alias = "template_id", default)]
    template_id: Option<String>,
    #[serde(alias = "Height", alias = "index")]
    height: u32,
    #[serde(
        alias = "PreviousHash",
        alias = "previous_hash",
        alias = "previousblockhash"
    )]
    previous_hash: String,
    #[serde(alias = "Timestamp", alias = "time", alias = "curtime")]
    timestamp: u64,
    #[serde(alias = "Nonce")]
    nonce: u64,
    #[serde(
        alias = "Difficulty",
        alias = "difficultyPoints",
        alias = "difficulty_points"
    )]
    difficulty: u64,
    #[serde(alias = "MerkleRoot", alias = "merkle_root")]
    merkle_root: String,
    #[serde(alias = "Hash", alias = "blockHash", alias = "block_hash")]
    hash: String,
    #[serde(alias = "Miner", default)]
    miner: Option<String>,
    #[serde(alias = "Transactions", default)]
    transactions: Vec<Transaction>,
}

pub fn pool_rpc_enabled() -> bool {
    env_flag_enabled("ALPHANUMERIC_RPC_ENABLED")
}

pub fn spawn_pool_rpc(
    blockchain: Arc<RwLock<Blockchain>>,
    node: Arc<Node>,
    default_wallet: Option<Wallet>,
) {
    if !pool_rpc_enabled() {
        return;
    }

    let bind_ip = std::env::var("ALPHANUMERIC_RPC_BIND")
        .ok()
        .and_then(|value| value.trim().parse::<IpAddr>().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

    if !bind_ip.is_loopback() && !env_flag_enabled("ALPHANUMERIC_RPC_ALLOW_REMOTE") {
        eprintln!(
            "Refusing to start Alphanumeric pool RPC on non-loopback address {}. Set ALPHANUMERIC_RPC_ALLOW_REMOTE=true only behind a firewall.",
            bind_ip
        );
        return;
    }

    let port = std::env::var("ALPHANUMERIC_RPC_PORT")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_RPC_PORT);

    let bind_addr = SocketAddr::new(bind_ip, port);
    let default_miner_address = default_wallet.as_ref().map(|wallet| wallet.address.clone());

    let state = PoolRpcState {
        blockchain,
        node,
        default_miner_address,
        default_wallet,
    };

    tokio::spawn(async move {
        let app = Router::new().route("/", post(handle_rpc)).with_state(state);

        println!("Alphanumeric pool RPC listening on http://{}", bind_addr);

        if let Err(err) = axum::Server::bind(&bind_addr)
            .serve(app.into_make_service())
            .await
        {
            eprintln!("Alphanumeric pool RPC stopped: {}", err);
        }
    });
}

async fn handle_rpc(
    State(state): State<PoolRpcState>,
    Json(request): Json<JsonRpcRequest>,
) -> impl IntoResponse {
    let id = request.id.clone();
    let result = match request.method.as_str() {
        "getinfo" => rpc_getinfo(&state).await,
        "getblockcount" => rpc_getblockcount(&state).await,
        "getbestblockhash" => rpc_getbestblockhash(&state).await,
        "getdifficulty" => rpc_getdifficulty(&state).await,
        "validateaddress" => rpc_validateaddress(&request.params).await,
        "getbalance" => rpc_getbalance(&state, &request.params).await,
        "sendtoaddress" => rpc_sendtoaddress(&state, &request.params).await,
        "getblocktemplate" => rpc_getblocktemplate(&state, &request.params).await,
        "submitminedblock" | "submitblock" => rpc_submitblock(&state, &request.params).await,
        other => Err(RpcError::method_not_found(format!(
            "method not found: {}",
            other
        ))),
    };

    let body = match result {
        Ok(value) => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(value),
            error: None,
        },
        Err(err) => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcErrorBody {
                code: err.code,
                message: err.message,
            }),
        },
    };

    (StatusCode::OK, Json(body))
}

async fn rpc_getinfo(state: &PoolRpcState) -> Result<Value, RpcError> {
    let chain = state.blockchain.read().await;
    let height = chain.get_latest_block_index();
    let best_hash = hex::encode(chain.get_latest_block_hash());
    let difficulty = chain.get_current_difficulty().await;
    let peers = state.node.peers.read().await.len();

    Ok(json!({
        "version": RPC_VERSION,
        "network": "mainnet",
        "height": height,
        "blockHeight": height,
        "difficulty": difficulty,
        "difficultyPoints": difficulty,
        "connectedPeers": peers,
        "peers": peers,
        "bestBlockHash": best_hash,
        "p2pPort": std::env::var("ALPHANUMERIC_PORT").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(7177),
        "rpc": true
    }))
}

async fn rpc_getblockcount(state: &PoolRpcState) -> Result<Value, RpcError> {
    let chain = state.blockchain.read().await;
    Ok(json!(chain.get_latest_block_index()))
}

async fn rpc_getbestblockhash(state: &PoolRpcState) -> Result<Value, RpcError> {
    let chain = state.blockchain.read().await;
    Ok(json!(hex::encode(chain.get_latest_block_hash())))
}

async fn rpc_getdifficulty(state: &PoolRpcState) -> Result<Value, RpcError> {
    let chain = state.blockchain.read().await;
    Ok(json!(chain.get_current_difficulty().await))
}

async fn rpc_validateaddress(params: &Value) -> Result<Value, RpcError> {
    let address = extract_string_param(params, "address")
        .ok_or_else(|| RpcError::invalid_params("missing address"))?;
    let valid = is_valid_alphanumeric_address(&address);

    Ok(json!({
        "isvalid": valid,
        "isValid": valid,
        "valid": valid,
        "address": address
    }))
}

async fn rpc_getbalance(state: &PoolRpcState, params: &Value) -> Result<Value, RpcError> {
    let address = extract_string_param(params, "address")
        .or_else(|| state.default_miner_address.clone())
        .ok_or_else(|| RpcError::invalid_params("missing address and no local wallet loaded"))?;

    if !is_valid_alphanumeric_address(&address) {
        return Err(RpcError::invalid_params("invalid address"));
    }

    let chain = state.blockchain.read().await;
    let balance = chain
        .get_wallet_balance(&address)
        .await
        .map_err(|e| RpcError::internal(format!("balance lookup failed: {}", e)))?;

    Ok(json!({
        "address": address,
        "balance": balance
    }))
}

async fn rpc_sendtoaddress(state: &PoolRpcState, params: &Value) -> Result<Value, RpcError> {
    let recipient = extract_string_param(params, "address")
        .or_else(|| extract_string_param(params, "recipient"))
        .ok_or_else(|| RpcError::invalid_params("missing recipient address"))?;

    if !is_valid_alphanumeric_address(&recipient) {
        return Err(RpcError::invalid_params("invalid recipient address"));
    }

    let amount = extract_amount_param(params)
        .ok_or_else(|| RpcError::invalid_params("missing or invalid amount"))?;

    if !amount.is_finite() || amount <= 0.0 {
        return Err(RpcError::invalid_params(
            "amount must be a positive finite number",
        ));
    }

    let wallet = state
        .default_wallet
        .as_ref()
        .ok_or_else(|| RpcError::internal("no unlocked local payout wallet loaded"))?;

    let sender = wallet.address.clone();

    if sender == recipient {
        return Err(RpcError::invalid_params(
            "sender and recipient cannot be the same address",
        ));
    }

    let fee = amount * FEE_PERCENTAGE;
    let total_cost = amount + fee;

    {
        let chain = state.blockchain.read().await;
        let balance = chain
            .get_wallet_balance(&sender)
            .await
            .map_err(|e| RpcError::internal(format!("balance lookup failed: {}", e)))?;

        if balance < total_cost {
            return Err(RpcError::internal(format!(
                "insufficient balance: required {:.8}, available {:.8}",
                total_cost, balance
            )));
        }
    }

    let timestamp = now_secs();
    let signing_message = format!(
        "{}:{}:{:.8}:{:.8}:{}",
        sender, recipient, amount, fee, timestamp
    );

    let signature = wallet
        .sign_transaction(signing_message.as_bytes())
        .await
        .ok_or_else(|| RpcError::internal("failed to sign payout transaction"))?;

    let mut transaction = Transaction::new(
        sender.clone(),
        recipient.clone(),
        amount,
        fee,
        timestamp,
        Some(signature),
    );

    transaction.pub_key = wallet.get_public_key_hex().await;

    if transaction.pub_key.is_none() {
        return Err(RpcError::internal(
            "payout wallet is missing its ML-DSA public key",
        ));
    }

    let tx_id = transaction.get_tx_id();

    {
        let chain = state.blockchain.write().await;
        chain
            .add_transaction(transaction.clone())
            .await
            .map_err(|e| RpcError::internal(format!("transaction submission failed: {}", e)))?;
    }

    state.node.gossip_transaction(&transaction).await;

    println!(
        "Pool RPC payout submitted: tx={} from={} to={} amount={:.8} fee={:.8}",
        tx_id, sender, recipient, amount, fee
    );

    Ok(json!(tx_id))
}

fn extract_amount_param(params: &Value) -> Option<f64> {
    match params {
        Value::Object(map) => map
            .get("amount")
            .or_else(|| map.get("value"))
            .and_then(value_as_f64),

        Value::Array(items) => {
            if let Some(value) = items.get(1).and_then(value_as_f64) {
                return Some(value);
            }

            items.iter().find_map(|item| {
                item.as_object()
                    .and_then(|map| map.get("amount").or_else(|| map.get("value")))
                    .and_then(value_as_f64)
            })
        }

        _ => None,
    }
}

fn value_as_f64(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        value
            .as_str()
            .and_then(|text| text.trim().parse::<f64>().ok())
    })
}

async fn rpc_getblocktemplate(state: &PoolRpcState, params: &Value) -> Result<Value, RpcError> {
    let miner_address = extract_string_param(params, "address")
        .or_else(|| state.default_miner_address.clone())
        .ok_or_else(|| RpcError::invalid_params("missing miner address"))?;

    if !is_valid_alphanumeric_address(&miner_address) {
        return Err(RpcError::invalid_params("invalid miner address"));
    }

    let chain = state.blockchain.read().await;
    let tip = chain
        .get_last_block()
        .ok_or_else(|| RpcError::internal("no chain tip available"))?;
    let height = tip.index.saturating_add(1);
    let timestamp = now_secs();
    let difficulty = Block::consensus_next_difficulty(
        tip.difficulty,
        timestamp.saturating_sub(tip.timestamp),
        height,
    );
    let reward = chain.get_block_reward(&[]);
    let reward_tx = Transaction::new(
        "MINING_REWARDS".to_string(),
        miner_address.clone(),
        reward,
        NETWORK_FEE,
        timestamp,
        None,
    );
    let transactions = vec![reward_tx];
    let merkle_root = Blockchain::calculate_merkle_root(&transactions)
        .map_err(|e| RpcError::internal(format!("merkle root calculation failed: {}", e)))?;
    let target = pow_target_hex(difficulty);
    let previous_hash = hex::encode(tip.hash);
    let merkle_hex = hex::encode(merkle_root);
    let template_id = format!("{}-{}-{}", height, &previous_hash[..16], timestamp);

    Ok(json!({
        "templateId": template_id,
        "template_id": template_id,
        "height": height,
        "index": height,
        "previousHash": previous_hash,
        "previous_hash": previous_hash,
        "previousblockhash": previous_hash,
        "previousTimestamp": tip.timestamp,
        "previous_timestamp": tip.timestamp,
        "parentDifficulty": tip.difficulty,
        "parent_difficulty": tip.difficulty,
        "difficulty": difficulty,
        "difficultyPoints": difficulty,
        "difficulty_points": difficulty,
        "target": target,
        "merkleRoot": merkle_hex,
        "merkle_root": merkle_hex,
        "timestamp": timestamp,
        "curtime": timestamp,
        "time": timestamp,
        "transactions": transactions,
        "reward": reward,
        "blockReward": reward,
        "block_reward": reward,
        "miner": miner_address
    }))
}

async fn rpc_submitblock(state: &PoolRpcState, params: &Value) -> Result<Value, RpcError> {
    let block_request: SubmitBlockRequest = extract_submit_request(params)?;

    let previous_hash = decode_32(&block_request.previous_hash, "previousHash")?;
    let merkle_root = decode_32(&block_request.merkle_root, "merkleRoot")?;
    let submitted_hash = decode_32(&block_request.hash, "hash")?;

    let mut block = Block {
        index: block_request.height,
        previous_hash,
        timestamp: block_request.timestamp,
        transactions: block_request.transactions,
        nonce: block_request.nonce,
        difficulty: block_request.difficulty,
        hash: submitted_hash,
        merkle_root,
    };

    let calculated_hash = block.calculate_hash_for_block();
    if calculated_hash != submitted_hash {
        return Err(RpcError::invalid_params(format!(
            "submitted hash mismatch: expected {}, got {}",
            hex::encode(calculated_hash),
            block_request.hash
        )));
    }
    block.hash = calculated_hash;

    {
        let chain = state.blockchain.read().await;
        chain
            .validate_new_block(&block)
            .await
            .map_err(|e| RpcError::internal(format!("block validation failed: {}", e)))?;
    }

    {
        let chain = state.blockchain.write().await;
        chain
            .finalize_block(block.clone(), block_request.miner.unwrap_or_default())
            .await
            .map_err(|e| RpcError::internal(format!("block finalization failed: {}", e)))?;
    }

    if let Err(err) = state.node.publish_block(block.clone(), "Pool RPC").await {
        eprintln!(
            "Accepted local pool block but failed to publish it: {}",
            err
        );
    }

    Ok(json!({
        "accepted": true,
        "blockHash": hex::encode(block.hash),
        "height": block.index
    }))
}

fn extract_submit_request(params: &Value) -> Result<SubmitBlockRequest, RpcError> {
    let value = match params {
        Value::Array(items) => items
            .first()
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing block submission object"))?,
        Value::Object(_) => params.clone(),
        _ => return Err(RpcError::invalid_params("invalid block submission params")),
    };

    serde_json::from_value(value)
        .map_err(|e| RpcError::invalid_params(format!("invalid block submission: {}", e)))
}

fn extract_string_param(params: &Value, key: &str) -> Option<String> {
    match params {
        Value::Object(map) => map
            .get(key)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        Value::Array(items) => {
            for item in items {
                if let Some(value) = extract_string_param(item, key) {
                    return Some(value);
                }
            }
            items
                .first()
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        }
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn decode_32(value: &str, field: &str) -> Result<[u8; 32], RpcError> {
    let normalized = value.trim().trim_start_matches("0x");
    let bytes = hex::decode(normalized)
        .map_err(|e| RpcError::invalid_params(format!("invalid {} hex: {}", field, e)))?;
    bytes
        .try_into()
        .map_err(|_| RpcError::invalid_params(format!("{} must be 32 bytes", field)))
}

fn is_valid_alphanumeric_address(address: &str) -> bool {
    address.len() == 40 && address.as_bytes().iter().all(|b| b.is_ascii_hexdigit())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn pow_target_hex(difficulty: u64) -> String {
    let max_target = BigUint::from_bytes_be(&MAX_TARGET_BYTES);
    let exponent = difficulty / 16;
    let target = if exponent >= 256 {
        BigUint::from(0u8)
    } else {
        max_target >> exponent as usize
    };

    let mut bytes = target.to_bytes_be();
    if bytes.len() > 32 {
        bytes = bytes[bytes.len() - 32..].to_vec();
    }
    if bytes.len() < 32 {
        let mut padded = vec![0u8; 32 - bytes.len()];
        padded.extend_from_slice(&bytes);
        bytes = padded;
    }

    hex::encode(bytes)
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            let value = value.trim();
            value.eq_ignore_ascii_case("true") || value == "1" || value.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn method_not_found(message: impl Into<String>) -> Self {
        Self {
            code: -32601,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: message.into(),
        }
    }
}
