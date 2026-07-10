# Standard daemon and CLI

This branch adds a conventional two-process operator interface without replacing the existing node runtime:

- `alphanumeric` remains the original interactive/full node executable.
- `alphanumericd` starts `alphanumeric` in headless mode, enables its loopback stats/explorer services, and exposes an authenticated JSON-RPC endpoint.
- `alphanumeric-cli` sends commands to the running `alphanumericd` process.

The wrapper deliberately reuses the existing blockchain, validation, networking, wallet, mining, bootstrap, and shutdown paths. It does not open the sled database in a second process.

## Build

```bash
cargo build --release
```

The resulting binaries are:

```text
target/release/alphanumeric
target/release/alphanumericd
target/release/alphanumeric-cli
```

On Windows they have the `.exe` suffix.

## Data directory

Defaults:

```text
Linux:   ~/.alphanumeric/
Windows: %APPDATA%\Alphanumeric\
macOS:   ~/Library/Application Support/Alphanumeric/
```

The directory contains the chain database, wallet/node identity keys, RPC cookie, PID file, peer cache, and optional debug log. Because the child node runs with this directory as its working directory, the existing `private.key`, `node_identity.key`, and instance-lock behavior remain compatible.

Override it with:

```bash
alphanumericd -datadir=/mnt/nvme/.alphanumeric
alphanumeric-cli -datadir=/mnt/nvme/.alphanumeric getblockchaininfo
```

## Configuration

Copy `contrib/alphanumeric.conf.example` to `<datadir>/alphanumeric.conf`.

A different file can be selected with:

```bash
alphanumericd -conf=/path/to/alphanumeric.conf
```

Command-line options override configuration-file values.

When `rpcuser` and `rpcpassword` are omitted, `alphanumericd` creates `<datadir>/.cookie` with restrictive Unix permissions. The CLI reads the same cookie automatically. Do not expose the RPC port to the public internet.

## Start and stop

Foreground operation:

```bash
./target/release/alphanumericd
```

Query it from another terminal:

```bash
./target/release/alphanumeric-cli getblockchaininfo
./target/release/alphanumeric-cli getconnectioncount
./target/release/alphanumeric-cli getblockcount
./target/release/alphanumeric-cli stop
```

`stop`, Ctrl-C, and SIGTERM request a graceful stop of the existing node process. The wrapper waits up to 30 seconds before forcing termination.

For systemd, run `alphanumericd` as the service process. Do not add shell backgrounding or `nohup`; systemd should supervise the foreground process.

## RPC commands

```text
help
getblockchaininfo
getnetworkinfo
getconnectioncount
getblockcount
getbestblockhash
getblockhash <height>
getblock <height>
getblockheader <height>
getdifficulty
getnetworkhashps
getmininginfo
getbalance <address>
getaddressinfo <address>
gettransactionat <height> <position>
getsupplyinfo
submittransaction '<signed transaction JSON>'
uptime
stop
```

The RPC envelope follows JSON-RPC 2.0. The command names are intentionally familiar, but this is not a claim of byte-for-byte Bitcoin Core RPC compatibility. In this first stage, `getblock` accepts a height because the existing explorer backend is height-indexed.

## Current limits

The first stage does not add `sendtoaddress`, private-key export, wallet unlock, or remote mining controls. Those operations must be integrated with the existing encrypted wallet/signing path rather than bypassing it. It also exposes peer count but not a full `getpeerinfo` list because the current safe API does not publish per-peer records.

`submittransaction` accepts an already signed transaction object and routes it through the node's existing transaction validation, mempool admission, and gossip path.

## Architecture

```text
alphanumeric-cli
       |
       | authenticated JSON-RPC (127.0.0.1:7176)
       v
alphanumericd
       |
       | loopback stats/explorer APIs
       v
alphanumeric (existing headless node)
       |
       +-- P2P / sync / relay
       +-- sled blockchain database
       +-- wallet and key files
       +-- mining and validation
```

This separation prevents the CLI from opening a live database or wallet independently while the node is running.
