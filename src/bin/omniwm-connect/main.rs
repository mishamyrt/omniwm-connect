use anyhow::{Context, Result, bail, ensure};
use asynchronous_codec::{Framed, FramedRead, FramedWrite};
use futures_util::{FutureExt, SinkExt, StreamExt, select};
use omniwm_connect::{home, ipc_codec, timeout};
use serde_json::{Value, json};
use smol::{Timer, Unblock, net::unix::UnixStream, process::Command};
use std::{io, time::Duration};

fn output() -> FramedWrite<Unblock<io::Stdout>, omniwm_connect::Lines> {
    FramedWrite::new(Unblock::with_capacity(65536, io::stdout()), ipc_codec())
}

async fn provider() -> Result<()> {
    let mut input = FramedRead::new(Unblock::with_capacity(65536, io::stdin()), ipc_codec());
    let mut out = output();
    let path = home().join("ipc.sock");
    loop {
        let Ok(socket) = UnixStream::connect(&path).await else {
            out.send(r#"["state","connected",false]"#.to_owned())
                .await?;
            select! {
                _ = FutureExt::fuse(Timer::after(Duration::from_secs(2))) => {},
                line = input.next().fuse() => {
                    let Some(line) = line else { return Ok(()) };
                    let frame: Value = serde_json::from_str(&line?)?;
                    out.send(json!(["result", frame[1], false, "daemon offline"]).to_string()).await?;
                }
            }
            continue;
        };
        let mut io = Framed::new(socket, ipc_codec());
        let mut pending = Vec::new();
        out.send(r#"["state","connected",true]"#.to_owned()).await?;
        loop {
            select! {
                line = input.next().fuse() => {
                    let Some(line) = line else { return Ok(()) };
                    let line = line?;
                    let frame: Value = serde_json::from_str(&line)?;
                    if frame[0] != "action" || frame.as_array().is_none_or(|a| a.len() != 4) {
                        let error = json!(["result", frame[1], false, "unsupported action"]);
                        out.send(error.to_string()).await?;
                        continue;
                    }
                    if frame[2] == "settings" {
                        let opened = Command::new("/usr/bin/open")
                            .arg("-t").arg(home().join("config.toml"))
                            .output().await.is_ok_and(|r| r.status.success());
                        let result = if opened { json!(["result",frame[1],true,true]) }
                            else { json!(["result",frame[1],false,"cannot open config.toml"]) };
                        out.send(result.to_string()).await?;
                        continue;
                    }
                    pending.push(frame[1].clone());
                    if io.send(line).await.is_err() { break; }
                }
                line = io.next().fuse() => {
                    let Some(Ok(line)) = line else { break };
                    let frame: Value = serde_json::from_str(&line)?;
                    if frame[0] == "result" { pending.retain(|id| *id != frame[1]); }
                    out.send(line).await?;
                }
            }
        }
        // Never replay actions (in particular, ring) after a lost reply.
        for id in pending {
            out.send(json!(["result", id, false, "connection lost"]).to_string())
                .await?;
        }
        out.send(r#"["state","connected",false]"#.to_owned())
            .await?;
        out.send(r#"["state","devices",[]]"#.to_owned()).await?;
        out.send(r#"["state","notifications",[]]"#.to_owned())
            .await?;
    }
}

async fn cli(args: &[String]) -> Result<Value> {
    let name = &args[0];
    match name.as_str() {
        "status" | "discover" | "watch" if args.len() == 1 => {}
        "pair" | "reject" | "unpair" | "ring" | "refresh" if args.len() == 2 => {}
        "accept" if args.len() == 3 => {}
        _ => bail!(
            "usage: omniwm-connect status | watch | discover | pair|reject|unpair|ring|refresh|menu DEVICE | accept DEVICE CODE"
        ),
    }
    let socket = UnixStream::connect(home().join("ipc.sock"))
        .await
        .context("cannot connect to omniwm-connect")?;
    let mut io = Framed::new(socket, ipc_codec());
    if name != "watch" {
        let params = json!({"device":args.get(1),"code":args.get(2).map(|s|s.replace(' ',"").to_ascii_uppercase())});
        io.send(json!(["action", "cli", name, params]).to_string())
            .await?;
    }
    let mut out = output();
    while let Some(line) = io.next().await {
        let line = line?;
        if name == "watch" {
            out.send(line).await?;
            continue;
        }
        let result: Value = serde_json::from_str(&line)?;
        if result[0] == "result" && result[1] == "cli" {
            ensure!(
                result[2] == true,
                "{}",
                result[3].as_str().unwrap_or("request failed")
            );
            return Ok(result[3].clone());
        }
    }
    bail!("daemon disconnected")
}

async fn open_menu(id: &str) -> Result<()> {
    let devices = timeout(Duration::from_secs(5), cli(&["status".into()])).await??;
    devices
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|d| d["id"] == id && d["online"] == true && d["paired"] == true)
        })
        .context("device unavailable")?;
    for args in [
        &["shell", "trigger", "omniwm-connect", "select", id][..],
        &["shell", "toggle", "omniwm-connect"][..],
    ] {
        let status = Command::new("omniwmctl").args(args).status().await?;
        ensure!(status.success(), "cannot toggle OmniWM Connect");
    }
    Ok(())
}

fn main() -> Result<()> {
    smol::block_on(async {
        let args: Vec<_> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            None => provider().await,
            Some("--version") if args.len() == 1 => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            Some("menu") if args.len() == 2 => open_menu(&args[1]).await,
            Some("watch") => cli(&args).await.map(|_| ()),
            _ => {
                let result = timeout(Duration::from_secs(5), cli(&args)).await??;
                println!("{}", serde_json::to_string_pretty(&result)?);
                Ok(())
            }
        }
    })
}
