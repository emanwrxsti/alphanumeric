use ring::rand::{SecureRandom, SystemRandom};
use std::{collections::HashMap, env, fs::{self, OpenOptions}, io::{self, Write}, net::{IpAddr, SocketAddr}, path::{Path, PathBuf}};

pub const DEFAULT_RPC_PORT: u16 = 7176;

#[derive(Clone, Debug)]
pub struct StandardConfig {
    pub datadir: PathBuf,
    pub db_path: PathBuf,
    pub bind: IpAddr,
    pub port: u16,
    pub max_connections: usize,
    pub max_peers: usize,
    pub seed_nodes: Vec<String>,
    pub rpc_bind: IpAddr,
    pub rpc_port: u16,
    pub cookie_file: PathBuf,
    pub rpc_user: Option<String>,
    pub rpc_password: Option<String>,
    pub stats_addr: SocketAddr,
    pub explorer_addr: SocketAddr,
    pub print_to_console: bool,
}

impl StandardConfig {
    pub fn load(args: &[String]) -> io::Result<Self> {
        let cli = cli_options(args);
        let mut datadir = cli.get("datadir").map(|v| expand(v)).unwrap_or_else(default_data_dir);
        let first_conf = cli.get("conf").map(|v| resolve(&datadir, v)).unwrap_or_else(|| datadir.join("alphanumeric.conf"));
        let mut values = config_file(&first_conf)?;
        if !cli.contains_key("datadir") {
            if let Some(value) = values.get("datadir") { datadir = expand(value); }
        }
        fs::create_dir_all(&datadir)?;
        let conf = cli.get("conf").map(|v| resolve(&datadir, v)).unwrap_or_else(|| datadir.join("alphanumeric.conf"));
        if conf != first_conf { values = config_file(&conf)?; }
        values.extend(cli);

        let ip = |key: &str, default: &str| -> io::Result<IpAddr> {
            values.get(key).map(String::as_str).unwrap_or(default).parse().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{key}: {e}")))
        };
        let u16v = |key: &str, default: u16| -> io::Result<u16> {
            values.get(key).map_or(Ok(default), |v| v.parse().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{key}: {e}"))))
        };
        let usizev = |key: &str, default: usize| -> io::Result<usize> {
            values.get(key).map_or(Ok(default), |v| v.parse().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{key}: {e}"))))
        };
        let stats_addr = SocketAddr::new(ip("statsbind", "127.0.0.1")?, u16v("statsport", 8787)?);
        let explorer_addr = SocketAddr::new(ip("explorerbind", "127.0.0.1")?, u16v("explorerport", 8788)?);
        Ok(Self {
            db_path: values.get("dbpath").map(|v| resolve(&datadir, v)).unwrap_or_else(|| datadir.join("blockchain.db")),
            cookie_file: values.get("rpccookiefile").map(|v| resolve(&datadir, v)).unwrap_or_else(|| datadir.join(".cookie")),
            bind: ip("bind", "0.0.0.0")?, port: u16v("port", 7177)?,
            max_connections: usizev("maxconnections", 200)?, max_peers: usizev("maxpeers", 50)?,
            seed_nodes: values.get("addnode").or_else(|| values.get("seednode")).map(|v| v.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
            rpc_bind: ip("rpcbind", "127.0.0.1")?, rpc_port: u16v("rpcport", DEFAULT_RPC_PORT)?,
            rpc_user: values.get("rpcuser").cloned(), rpc_password: values.get("rpcpassword").cloned(),
            stats_addr, explorer_addr,
            print_to_console: bool_value(values.get("printtoconsole"), true), datadir,
        })
    }

    pub fn rpc_url(&self) -> String { format!("http://{}", SocketAddr::new(self.rpc_bind, self.rpc_port)) }
    pub fn stats_url(&self) -> String { format!("http://{}", self.stats_addr) }
    pub fn explorer_url(&self) -> String { format!("http://{}", self.explorer_addr) }
    pub fn pid_file(&self) -> PathBuf { self.datadir.join("alphanumeric.pid") }
    pub fn debug_log(&self) -> PathBuf { self.datadir.join("debug.log") }

    pub fn rpc_credentials(&self) -> io::Result<(String, String)> {
        match (&self.rpc_user, &self.rpc_password) {
            (Some(u), Some(p)) => return Ok((u.clone(), p.clone())),
            (Some(_), None) | (None, Some(_)) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "rpcuser and rpcpassword must be set together")),
            _ => {}
        }
        if let Ok(text) = fs::read_to_string(&self.cookie_file) {
            if let Some(pair) = credentials(text.trim()) { return Ok(pair); }
        }
        if let Some(parent) = self.cookie_file.parent() { fs::create_dir_all(parent)?; }
        let mut random = [0u8; 32];
        SystemRandom::new().fill(&mut random).map_err(|_| io::Error::other("failed to generate RPC cookie"))?;
        let pair = ("__cookie__".to_string(), hex::encode(random));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&self.cookie_file)?;
        private_permissions(&self.cookie_file)?;
        writeln!(file, "{}:{}", pair.0, pair.1)?;
        file.sync_all()?;
        Ok(pair)
    }

    pub fn child_environment(&self) -> Vec<(String, String)> {
        let mut envs = vec![
            ("ALPHANUMERIC_HEADLESS".into(), "true".into()),
            ("ALPHANUMERIC_DB_PATH".into(), self.db_path.to_string_lossy().into_owned()),
            ("ALPHANUMERIC_BIND_IP".into(), self.bind.to_string()),
            ("ALPHANUMERIC_PORT".into(), self.port.to_string()),
            ("ALPHANUMERIC_MAX_CONNECTIONS".into(), self.max_connections.to_string()),
            ("ALPHANUMERIC_MAX_PEERS".into(), self.max_peers.to_string()),
            ("ALPHANUMERIC_STATS_ENABLED".into(), "true".into()),
            ("ALPHANUMERIC_STATS_BIND".into(), self.stats_addr.ip().to_string()),
            ("ALPHANUMERIC_STATS_PORT".into(), self.stats_addr.port().to_string()),
            ("ALPHANUMERIC_EXPLORER_API".into(), self.explorer_addr.to_string()),
            ("ALPHANUMERIC_PEER_CACHE_PATH".into(), self.datadir.join("peers.json").to_string_lossy().into_owned()),
        ];
        if !self.seed_nodes.is_empty() { envs.push(("ALPHANUMERIC_SEED_NODES".into(), self.seed_nodes.join(","))); }
        envs
    }
}

pub fn basic_auth_header(user: &str, password: &str) -> String { format!("Basic {}", base64(format!("{user}:{password}").as_bytes())) }

pub fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(v) = env::var_os("APPDATA") { return PathBuf::from(v).join("Alphanumeric"); }
    #[cfg(target_os = "macos")]
    if let Some(v) = env::var_os("HOME") { return PathBuf::from(v).join("Library/Application Support/Alphanumeric"); }
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join(".alphanumeric")
}

fn cli_options(args: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new(); let mut i = 1;
    while i < args.len() {
        if !args[i].starts_with('-') { i += 1; continue; }
        let arg = args[i].trim_start_matches('-');
        if let Some((k,v)) = arg.split_once('=') { out.insert(k.to_ascii_lowercase(), v.to_string()); }
        else if matches!(arg, "datadir" | "conf") && i + 1 < args.len() { out.insert(arg.to_string(), args[i+1].clone()); i += 1; }
        else { out.insert(arg.to_ascii_lowercase(), "1".into()); }
        i += 1;
    }
    out
}

fn config_file(path: &Path) -> io::Result<HashMap<String, String>> {
    let text = match fs::read_to_string(path) { Ok(v) => v, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()), Err(e) => return Err(e) };
    let mut out = HashMap::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim(); if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') { continue; }
        let (k,v) = line.split_once('=').ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("{}:{} expected key=value", path.display(), n+1)))?;
        let v = v.split(['#',';']).next().unwrap_or("").trim(); out.insert(k.trim().to_ascii_lowercase(), v.to_string());
    }
    Ok(out)
}
fn expand(v: &str) -> PathBuf { if let Some(rest) = v.strip_prefix("~/") { if let Some(home) = env::var_os("HOME") { return PathBuf::from(home).join(rest); } } PathBuf::from(v) }
fn resolve(base: &Path, v: &str) -> PathBuf { let p = expand(v); if p.is_absolute() { p } else { base.join(p) } }
fn bool_value(v: Option<&String>, default: bool) -> bool { v.map_or(default, |v| !matches!(v.to_ascii_lowercase().as_str(), "0"|"false"|"no"|"off")) }
fn credentials(v: &str) -> Option<(String,String)> { let (u,p)=v.split_once(':')?; (!u.is_empty()&&!p.is_empty()).then(|| (u.into(),p.into())) }
fn base64(input: &[u8]) -> String { const T:&[u8;64]=b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"; let mut o=String::new(); for c in input.chunks(3){let a=c[0];let b=*c.get(1).unwrap_or(&0);let d=*c.get(2).unwrap_or(&0);o.push(T[(a>>2)as usize]as char);o.push(T[(((a&3)<<4)|(b>>4))as usize]as char);o.push(if c.len()>1{T[(((b&15)<<2)|(d>>6))as usize]as char}else{'='});o.push(if c.len()>2{T[(d&63)as usize]as char}else{'='});} o }
#[cfg(unix)] fn private_permissions(path:&Path)->io::Result<()>{use std::os::unix::fs::PermissionsExt;fs::set_permissions(path,fs::Permissions::from_mode(0o600))}
#[cfg(not(unix))] fn private_permissions(_: &Path)->io::Result<()>{Ok(())}

#[cfg(test)] mod tests { use super::*; #[test] fn auth(){assert_eq!(basic_auth_header("Aladdin","open sesame"),"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");} }
