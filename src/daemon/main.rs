mod clipboard;
mod hub;
mod identity;
mod network;
mod notifications;

use anyhow::{Context, Result, ensure};
use async_signal::{Signal, Signals};
use asynchronous_codec::Framed;
use futures_util::{FutureExt, SinkExt, StreamExt, select};
use hub::Hub;
use omniwm_connect::{home, ipc_codec};
use serde::Deserialize;
use serde_json::{Value, json};
use smol::{
    LocalExecutor, Timer,
    net::unix::{UnixListener, UnixStream},
};
use std::{
    fs,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
type Shared = Arc<Mutex<Hub>>;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    device_name: String,
    system_notifications: bool,
    sound: bool,
    clipboard: bool,
    udp_port: u16,
    broadcast: bool,
    mdns: bool,
    hosts: Vec<Ipv4Addr>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_name: "Mac".into(),
            system_notifications: true,
            sound: false,
            clipboard: false,
            udp_port: 1716,
            broadcast: true,
            mdns: true,
            hosts: vec![],
        }
    }
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

async fn client(socket: UnixStream, hub: Shared) -> Result<()> {
    let mut io = Framed::new(socket, ipc_codec());
    let (mut updates, initial) = {
        let h = hub.lock().unwrap();
        (h.updates.new_receiver(), h.snapshot())
    };
    for frame in initial {
        io.send(frame).await?;
    }
    loop {
        let reply = select! {
            frame = updates.recv_direct().fuse() => frame?,
            line = io.next().fuse() => {
                let Some(line) = line else { break };
                let (kind, id, name, args): (String, String, String, Value) =
                    serde_json::from_str(&line?)?;
                ensure!(kind == "action" && id.len() <= 256, "invalid action");
                let result = hub.lock().unwrap().action(&name, &args);
                match result {
                    Ok(value) => json!(["result", id, true, value]),
                    Err(e) => json!(["result", id, false, e.to_string()])
                }.to_string()
            }
        };
        io.send(reply).await?;
    }
    Ok(())
}

async fn ipc(executor: &LocalExecutor<'_>, server: UnixListener, hub: Shared) -> Result<()> {
    let mut tick = Timer::interval(Duration::from_secs(1));
    loop {
        select! {
            result = server.accept().fuse() => {
                let (socket, _) = result?;
                executor.spawn(client(socket, hub.clone())).detach();
            }
            _ = tick.next().fuse() => hub.lock().unwrap().expire(),
        }
    }
}

fn main() -> Result<()> {
    let dir = home();
    if !dir.try_exists()? {
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    } else if fs::metadata(&dir)?.permissions().mode() & 0o077 != 0 {
        ensure!(
            std::env::var_os("OMNIWM_CONNECT_HOME").is_none(),
            "OMNIWM_CONNECT_HOME must point to a dedicated private directory (mode 700)"
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let lock = fs::File::create(dir.join("daemon.lock"))?;
    lock.try_lock().context("daemon already running")?;
    let path = dir.join("config.toml");
    if !path.try_exists()? {
        save(&path, include_bytes!("../../config.example.toml"))?;
    }
    let config: Config = toml::from_str(&fs::read_to_string(path)?)?;
    ensure!(
        !config.device_name.is_empty() && network::clean(&config.device_name) == config.device_name,
        "invalid device_name"
    );
    let executor = LocalExecutor::new();
    smol::block_on(executor.run(serve(&executor, dir, config)))
}

async fn serve(
    executor: &LocalExecutor<'_>,
    dir: std::path::PathBuf,
    config: Config,
) -> Result<()> {
    let socket = dir.join("ipc.sock");
    if socket.try_exists()? {
        fs::remove_file(&socket)?;
    }
    let server = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let mut hub = Hub::new(dir, config)?;
    if hub.config.system_notifications {
        if let Some(helper) = std::env::args_os().nth(1) {
            let (sender, receiver) = smol::channel::bounded(128);
            hub.notifications = Some(sender);
            executor
                .spawn(notifications::run(helper.into(), receiver))
                .detach();
        } else {
            eprintln!("No notification helper specified. IPC remains active.");
        }
    }
    let hub = Arc::new(Mutex::new(hub));
    if hub.lock().unwrap().config.clipboard {
        executor.spawn(clipboard::run(hub.clone())).detach();
    }
    let mut signals = Signals::new([Signal::Term, Signal::Int])?;
    let result = select! {
        r = network::run(executor, hub.clone()).fuse() => r,
        r = ipc(executor, server, hub).fuse() => r,
        _ = signals.next().fuse() => Ok(()),
    };
    let _ = fs::remove_file(socket);
    result
}
