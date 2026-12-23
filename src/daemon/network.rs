use super::{
    Shared, clipboard,
    hub::{
        BATTERY, CONNECTIVITY, CONNECTIVITY_REQUEST, Link, NOTE, NOTE_ACTION, NOTE_REPLY, RING,
        TELEPHONY, packet,
    },
};
use anyhow::{Context, Result, ensure};
use async_openssl::SslStream;
use asynchronous_codec::Framed;
use futures_util::{FutureExt, SinkExt, StreamExt, select};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use omniwm_connect::{Lines, timeout};
use serde_json::{Value, json};
use smol::{
    LocalExecutor, Timer, channel,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    lock::{Semaphore, SemaphoreGuardArc},
    net::{TcpListener, TcpStream, UdpSocket},
};
use socket2::{SockRef, TcpKeepalive};
use std::{net::Ipv4Addr, pin::Pin, sync::Arc, time::Duration};

const PORT: u16 = 1716;
const IDENTITY: &str = "kdeconnect.identity";
const MDNS: &str = "_kdeconnect._udp.local.";
const LIMIT: usize = 512 * 1024;
type Wire = Framed<SslStream<TcpStream>, Lines>;

pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !"\"',;:.!?()[]<>".contains(*c))
        .take(32)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn parse(msg: &Value, local: &str) -> Result<(String, u64)> {
    ensure!(msg["type"] == IDENTITY, "expected identity");
    let b = &msg["body"];
    let id = b["deviceId"].as_str().context("missing device ID")?;
    ensure!(
        id != local
            && (32..=38).contains(&id.len())
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "invalid or own ID"
    );
    let version = b["protocolVersion"].as_u64().context("missing version")?;
    ensure!(matches!(version, 7 | 8), "unsupported version");
    if let Some(target) = b.get("targetDeviceId") {
        ensure!(target == local, "wrong target");
    }
    if let Some(v) = b.get("targetProtocolVersion") {
        ensure!(v == 8 || v == "8", "wrong target version");
    }
    Ok((id.into(), version))
}

async fn handshake(
    hub: &Shared,
    mut tcp: TcpStream,
    discovered: Option<Value>,
    ours: &Value,
) -> Result<(String, String, Link, Wire, channel::Receiver<String>)> {
    let identity = hub.lock().unwrap().identity.clone();
    let outgoing = discovered.is_some();
    let address = tcp.peer_addr()?.ip();
    let mut peer = if let Some(msg) = discovered {
        let (id, version) = parse(&msg, &identity.id)?;
        let mut reply = ours.clone();
        reply["targetDeviceId"] = id.into();
        reply["targetProtocolVersion"] = version.into();
        tcp.write_all(format!("{}\n", packet(IDENTITY, reply)).as_bytes())
            .await?;
        msg
    } else {
        // The sender waits for our TLS ClientHello after this line.
        let mut buf = Vec::new();
        BufReader::new((&mut tcp).take(LIMIT as u64))
            .read_until(b'\n', &mut buf)
            .await?;
        ensure!(buf.last() == Some(&b'\n'), "incomplete identity");
        serde_json::from_slice(&buf)?
    };
    let (id, version) = parse(&peer, &identity.id)?;
    let pin = hub.lock().unwrap().pin(&id, version)?;
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10))
        .with_retries(3);
    SockRef::from(&tcp).set_tcp_keepalive(&keepalive)?;
    let mut tls = SslStream::new(identity.session(id.clone(), pin)?, tcp)?;
    // The TCP initiator acts as the TLS server in KDE Connect.
    if outgoing {
        Pin::new(&mut tls).accept().await?;
    } else {
        Pin::new(&mut tls).connect().await?;
    }
    let cert = tls
        .ssl()
        .peer_certificate()
        .context("no peer certificate")?;
    let mut wire = Framed::new(tls, Lines::new(LIMIT));
    if version >= 8 {
        wire.send(packet(IDENTITY, ours.clone())).await?;
        peer = serde_json::from_str(&wire.next().await.context("missing secure identity")??)?;
        let (secure_id, secure_version) = parse(&peer, &identity.id)?;
        ensure!(
            secure_id == id && secure_version == version,
            "identity changed after TLS"
        );
    }
    let b = &peer["body"];
    let name = clean(b["deviceName"].as_str().unwrap_or_default());
    ensure!(!name.is_empty(), "no device name");
    let supports = |caps: &str, packet: &str| {
        b[caps]
            .as_array()
            .is_some_and(|items| items.iter().any(|c| c == packet))
    };
    let (tx, rx) = channel::bounded(32);
    Ok((
        id,
        name,
        Link {
            cert,
            version,
            tx,
            address,
            accepts_clipboard: supports("incomingCapabilities", clipboard::UPDATE),
            accepts_clipboard_connect: supports("incomingCapabilities", clipboard::CONNECT),
            can_ring: supports("incomingCapabilities", RING),
            supports_connectivity: supports("outgoingCapabilities", CONNECTIVITY),
            supports_telephony: supports("outgoingCapabilities", TELEPHONY),
            accepts_connectivity_request: supports("incomingCapabilities", CONNECTIVITY_REQUEST),
            outgoing,
            opened: std::time::Instant::now(),
        },
        wire,
        rx,
    ))
}

async fn exchange(
    hub: &Shared,
    id: &str,
    mut wire: Wire,
    rx: channel::Receiver<String>,
    tx: &channel::WeakSender<String>,
) -> Result<()> {
    loop {
        select! {
            line = wire.next().fuse() => {
                let Some(line) = line else { break };
                let msg = serde_json::from_str(&line?)?;
                let mut h = hub.lock().unwrap();
                let Some(tx) = tx.upgrade() else { break };
                if !h.current(id, &tx) { break; }
                h.receive(id, msg)?;
            }
            line = rx.recv().fuse() => {
                let Ok(line) = line else { break };
                timeout(Duration::from_secs(10), wire.send(line)).await??;
            }
        }
    }
    let _ = timeout(Duration::from_secs(1), SinkExt::close(&mut wire)).await;
    Ok(())
}

enum Origin {
    Incoming(TcpStream),
    Outgoing(Ipv4Addr, u16, Value),
}

async fn session(
    hub: Shared,
    origin: Origin,
    ours: Arc<Value>,
    permit: SemaphoreGuardArc,
) -> Result<()> {
    let (id, name, link, wire, rx) = timeout(Duration::from_secs(10), async {
        let (tcp, msg) = match origin {
            Origin::Incoming(s) => (s, None),
            Origin::Outgoing(ip, port, msg) => (TcpStream::connect((ip, port)).await?, Some(msg)),
        };
        handshake(&hub, tcp, msg, &ours).await
    })
    .await??;
    drop(permit);
    let tx = link.tx.downgrade();
    if !hub.lock().unwrap().connect(&id, name, link)? {
        return Ok(());
    }
    let result = exchange(&hub, &id, wire, rx, &tx).await;
    let mut h = hub.lock().unwrap();
    if tx.upgrade().is_some_and(|tx| h.current(&id, &tx)) {
        h.disconnect(&id);
    }
    result
}

fn start_mdns(
    executor: &LocalExecutor<'_>,
    id: &str,
    port: u16,
    udp: Arc<UdpSocket>,
    announcement: Arc<String>,
) -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()?;
    let props = [("id", id), ("protocol", "8")];
    let service = ServiceInfo::new(MDNS, id, &format!("{id}.local."), "", port, &props[..])?
        .enable_addr_auto();
    daemon.register(service)?;
    let events = daemon.browse(MDNS)?;
    let local = id.to_owned();
    let udp_port = udp.local_addr()?.port();
    executor
        .spawn(async move {
            while let Ok(event) = events.recv_async().await {
                if let ServiceEvent::ServiceResolved(info) = event
                    && info.get_property_val_str("id") != Some(&local)
                {
                    for ip in info.get_addresses_v4() {
                        let _ = udp.send_to(announcement.as_bytes(), (ip, udp_port)).await;
                    }
                }
            }
        })
        .detach();
    Ok(daemon)
}

pub async fn run(executor: &LocalExecutor<'_>, hub: Shared) -> Result<()> {
    let (local, config, discover) = {
        let h = hub.lock().unwrap();
        (
            h.identity.id.clone(),
            h.config.clone(),
            h.discover.1.clone(),
        )
    };
    let udp = Arc::new(
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, config.udp_port))
            .await
            .with_context(|| format!("cannot bind UDP {} (is Soduto running?)", config.udp_port))?,
    );
    udp.set_broadcast(true)?;
    let mut listener = None;
    for port in PORT..=1764 {
        if let Ok(l) = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            listener = Some(l);
            break;
        }
    }
    let listener = listener.context("no free KDE Connect TCP port")?;
    let port = listener.local_addr()?.port();
    let mut incoming = vec![BATTERY, NOTE, CONNECTIVITY, TELEPHONY];
    let mut outgoing = vec![
        "kdeconnect.battery.request",
        "kdeconnect.notification.request",
        NOTE_ACTION,
        NOTE_REPLY,
        CONNECTIVITY_REQUEST,
        RING,
    ];
    if config.clipboard {
        incoming.extend([clipboard::UPDATE, clipboard::CONNECT]);
        outgoing.extend([clipboard::UPDATE, clipboard::CONNECT]);
    }
    let ours = Arc::new(json!({
        "deviceId": local,
        "protocolVersion": 8,
        "deviceName": config.device_name,
        "deviceType": "laptop",
        "incomingCapabilities": incoming,
        "outgoingCapabilities": outgoing
    }));
    let mut broadcast = (*ours).clone();
    broadcast["tcpPort"] = port.into();
    let announcement = Arc::new(format!("{}\n", packet(IDENTITY, broadcast)));
    let _mdns = config.mdns.then(|| {
        start_mdns(executor, &local, port, udp.clone(), announcement.clone())
            .map_err(|e| eprintln!("mDNS: {e}"))
    });
    let mut hosts = config.hosts;
    if config.broadcast {
        hosts.push(Ipv4Addr::BROADCAST);
    }
    let mut tick = Timer::interval_at(std::time::Instant::now(), Duration::from_secs(60));
    let slots = Arc::new(Semaphore::new(16));
    let mut buf = vec![0; 65536];
    loop {
        let origin = select! {
            _ = discover.recv().fuse() => None,
            _ = tick.next().fuse() => {
                if !hub.lock().unwrap().needs_discovery() { continue; }
                None
            }
            conn = listener.accept().fuse() => Some(Origin::Incoming(conn?.0)),
            datagram = udp.recv_from(&mut buf).fuse() => {
                let (n, addr) = datagram?;
                let std::net::IpAddr::V4(ip) = addr.ip() else { continue };
                let Ok(msg) = serde_json::from_slice::<Value>(&buf[..n]) else { continue };
                let Ok((id, _)) = parse(&msg, &local) else { continue };
                if hub.lock().unwrap().online(&id) { continue; }
                let port = msg["body"]["tcpPort"].as_u64().unwrap_or(PORT.into());
                if !(1714..=1764).contains(&port) { continue; }
                Some(Origin::Outgoing(ip, port as u16, msg))
            }
        };
        let Some(origin) = origin else {
            for ip in &hosts {
                if let Err(e) = udp
                    .send_to(announcement.as_bytes(), (*ip, config.udp_port))
                    .await
                {
                    eprintln!("discovery: {e}");
                }
            }
            continue;
        };
        if let Some(permit) = slots.try_acquire_arc() {
            let hub = hub.clone();
            let ours = ours.clone();
            executor
                .spawn(async move {
                    if let Err(e) = session(hub, origin, ours, permit).await {
                        eprintln!("connection: {e:#}");
                    }
                })
                .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, hub::Hub};
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn hub(dir: &TempDir) -> Shared {
        Arc::new(Mutex::new(
            Hub::new(
                dir.path().into(),
                Config {
                    system_notifications: false,
                    clipboard: true,
                    ..Config::default()
                },
            )
            .unwrap(),
        ))
    }

    fn identity(h: &Shared) -> Value {
        json!({"deviceId":h.lock().unwrap().identity.id,"protocolVersion":8,"deviceName":"Test","incomingCapabilities":[RING,clipboard::UPDATE,clipboard::CONNECT]})
    }

    async fn pair_tcp() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        (a, listener.accept().await.unwrap().0)
    }

    #[test]
    fn mutual_tls_pair_and_plugins() -> Result<()> {
        smol::block_on(async {
            let dir = TempDir::new()?;
            let phone_dir = TempDir::new()?;
            let mac = hub(&dir);
            let phone = hub(&phone_dir);
            let a = identity(&mac);
            let b = identity(&phone);
            let id = b["deviceId"].as_str().unwrap();
            let args = json!({"device":id});
            let (client, server) = pair_tcp().await;
            let (left, right) = timeout(Duration::from_secs(5), async {
                futures_util::try_join!(
                    handshake(&mac, client, Some(json!({"type":IDENTITY,"body":b})), &a),
                    handshake(&phone, server, None, &b)
                )
            })
            .await??;
            let (_, name, link, wire, rx) = left;
            let (_, _, _, mut remote, _) = right;
            let tx = link.tx.downgrade();
            mac.lock().unwrap().connect(id, name, link)?;
            let (ipc_client, ipc_server) = smol::net::unix::UnixStream::pair()?;
            let ipc = smol::spawn(crate::client(ipc_server, mac.clone()));
            let mut io = Framed::new(ipc_client, omniwm_connect::ipc_codec());
            let task = {
                let mac = mac.clone();
                let id = id.to_owned();
                smol::spawn(async move { exchange(&mac, &id, wire, rx, &tx).await })
            };
            let simulate = async {
                let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                assert_eq!(frame[2][0]["paired"], false);
                assert!(mac.lock().unwrap().action("ring", &args).is_err());
                assert!(mac.lock().unwrap().clipboard_targets(true).is_empty());
                remote
                    .send(packet(clipboard::UPDATE, json!({"content":"unpaired"})))
                    .await?;
                remote
                    .send(packet(BATTERY, json!({"currentCharge":99})))
                    .await?;
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs();
                remote
                    .send(packet(
                        "kdeconnect.pair",
                        json!({"pair":true,"timestamp":ts}),
                    ))
                    .await?;
                let _initial_notes = io.next().await.unwrap()?;
                let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                assert!(frame[2][0]["battery"].is_null());
                assert!(mac.lock().unwrap().clipboard.is_none());
                let code = &frame[2][0]["pairing"]["code"];
                assert_eq!(code.as_str().unwrap().len(), 8);
                let pending = mac.lock().unwrap().action("pair", &args)?;
                assert_eq!(pending["confirmOn"], "mac");
                assert_eq!(&pending["code"], code);
                assert!(mac.lock().unwrap().action("accept", &args).is_err());
                io.send(json!(["action","test","accept",{"device":id,"code":code}]).to_string())
                    .await?;
                for kind in [
                    "kdeconnect.pair",
                    "kdeconnect.battery.request",
                    "kdeconnect.notification.request",
                ] {
                    let msg: Value = serde_json::from_str(&remote.next().await.unwrap()?)?;
                    assert_eq!(msg["type"], kind);
                }
                let board = objc2_app_kit::NSPasteboard::pasteboardWithUniqueName();
                let mut clipboard = clipboard::Clipboard::new(&board);
                let text = objc2_foundation::ns_string!("public.utf8-plain-text");
                board.clearContents();
                assert!(board.setString_forType(objc2_foundation::ns_string!("Mac 👋"), text));
                clipboard.sync(&mac, &board).await;
                let msg: Value = serde_json::from_str(&remote.next().await.unwrap()?)?;
                assert_eq!(msg["type"], clipboard::UPDATE);
                assert_eq!(msg["body"]["content"], "Mac 👋");
                remote
                    .send(packet(clipboard::UPDATE, json!({"content":"Android 👋"})))
                    .await?;
                remote
                    .send(packet(
                        BATTERY,
                        json!({"currentCharge":72,"isCharging":true}),
                    ))
                    .await?;
                remote
                    .send(packet(
                        NOTE,
                        json!({"id":"msg","title":"Test","text":"Hello 👋",
                            "actions":["Отметить", null, "", "Отметить", "Hide"],
                            "requestReplyId":"thread-1"}),
                    ))
                    .await?;
                loop {
                    let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                    if frame[1] == "notification" {
                        assert_eq!(frame[2]["text"], "Hello 👋");
                        assert_eq!(frame[2]["clearable"], false);
                        assert_eq!(frame[2]["actions"], json!(["Отметить", "Hide"]));
                        assert_eq!(frame[2]["requestReplyId"], "thread-1");
                        break;
                    }
                }
                clipboard.sync(&mac, &board).await;
                assert_eq!(board.stringForType(text).unwrap().to_string(), "Android 👋");
                // An echo would arrive before the next ring packet.
                clipboard.sync(&mac, &board).await;
                assert!(
                    mac.lock()
                        .unwrap()
                        .action("dismiss", &json!({"identifier":format!("{id}/msg")}))
                        .is_err()
                );
                let state = mac.lock().unwrap().action("status", &Value::Null)?;
                assert_eq!(state[0]["battery"], 72);
                assert_eq!(state[0]["charging"], true);
                assert_eq!(state[0]["notifications"], 1);
                let identifier = format!("{id}/msg");
                let button = json!({"identifier":identifier,"action":"Отметить"});
                let reply =
                    json!({"identifier":identifier,"requestReplyId":"thread-1","message":"Да 👋"});
                for (name, invalid) in [
                    (
                        "notificationAction",
                        json!({"identifier":identifier,"action":"Unknown"}),
                    ),
                    (
                        "notificationReply",
                        json!({"identifier":identifier,"requestReplyId":"old","message":"Wrong chat"}),
                    ),
                    (
                        "notificationReply",
                        json!({"identifier":identifier,"requestReplyId":"thread-1","message":"  "}),
                    ),
                ] {
                    assert!(mac.lock().unwrap().action(name, &invalid).is_err());
                }
                for (name, params, kind, expected) in [
                    (
                        "notificationAction",
                        &button,
                        NOTE_ACTION,
                        json!({"key":"msg","action":"Отметить"}),
                    ),
                    (
                        "notificationReply",
                        &reply,
                        NOTE_REPLY,
                        json!({"requestReplyId":"thread-1","message":"Да 👋"}),
                    ),
                ] {
                    io.send(json!(["action", "test", name, params]).to_string())
                        .await?;
                    let msg: Value = serde_json::from_str(&remote.next().await.unwrap()?)?;
                    assert_eq!(msg["type"], kind);
                    assert_eq!(msg["body"], expected);
                }
                io.send(json!(["action", "r42", "ring", args]).to_string())
                    .await?;
                let msg: Value = serde_json::from_str(&remote.next().await.unwrap()?)?;
                assert_eq!(msg["type"], RING);
                remote
                    .send(packet(NOTE, json!({"id":"msg","isCancel":true})))
                    .await?;
                loop {
                    let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                    if frame[1] == "cancel" {
                        break;
                    }
                }
                assert!(
                    mac.lock()
                        .unwrap()
                        .action("notificationAction", &button)
                        .is_err()
                );
                assert!(
                    mac.lock()
                        .unwrap()
                        .action("notificationReply", &reply)
                        .is_err()
                );
                assert_eq!(
                    mac.lock().unwrap().action("status", &Value::Null)?[0]["notifications"],
                    0
                );
                remote
                    .send(packet(
                        NOTE,
                        json!({"id":"thread/opaque","isClearable":true}),
                    ))
                    .await?;
                loop {
                    let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                    if frame[1] == "notification" {
                        assert_eq!(frame[2]["clearable"], true);
                        break;
                    }
                }
                let identifier = format!("{id}/thread/opaque");
                io.send(json!(["action","hide","dismiss",{"identifier":identifier}]).to_string())
                    .await?;
                let msg: Value = serde_json::from_str(&remote.next().await.unwrap()?)?;
                assert_eq!(msg["type"], "kdeconnect.notification.request");
                assert_eq!(msg["body"], json!({"cancel":"thread/opaque"}));
                loop {
                    let frame: Value = serde_json::from_str(&io.next().await.unwrap()?)?;
                    if frame[1] == "hide" {
                        assert_eq!(frame, json!(["result", "hide", true, true]));
                    } else if frame[1] == "cancel" {
                        assert_eq!(frame[2], json!({"device":id,"id":"thread/opaque"}));
                        break;
                    }
                }
                assert!(
                    mac.lock()
                        .unwrap()
                        .action("dismiss", &json!({"identifier":identifier}))
                        .is_err()
                );
                assert_eq!(
                    mac.lock().unwrap().action("status", &Value::Null)?[0]["notifications"],
                    0
                );
                Ok::<_, anyhow::Error>(())
            };
            timeout(Duration::from_secs(5), simulate).await??;
            task.cancel().await;
            ipc.cancel().await;
            let restarted = hub(&dir);
            assert_eq!(identity(&restarted), a);
            let pin = phone.lock().unwrap().identity.cert.to_der()?;
            assert_eq!(restarted.lock().unwrap().pin(id, 8)?, Some(pin));
            assert!(restarted.lock().unwrap().pin(id, 7).is_err());
            let (client, server) = pair_tcp().await;
            let (left, _) = futures_util::try_join!(
                handshake(
                    &restarted,
                    client,
                    Some(json!({"type":IDENTITY,"body":b})),
                    &a
                ),
                handshake(&phone, server, None, &b)
            )?;
            let (_, name, link, _wire, rx) = left;
            let board = objc2_app_kit::NSPasteboard::pasteboardWithUniqueName();
            let mut clipboard = clipboard::Clipboard::new(&board);
            board.clearContents();
            assert!(board.setString_forType(
                objc2_foundation::ns_string!("offline copy"),
                objc2_foundation::ns_string!("public.utf8-plain-text"),
            ));
            clipboard.sync(&restarted, &board).await;
            restarted.lock().unwrap().connect(id, name, link)?;
            clipboard.sync(&restarted, &board).await;
            let msg: Value =
                serde_json::from_str(&std::iter::from_fn(|| rx.try_recv().ok()).last().unwrap())?;
            assert_eq!(msg["type"], clipboard::CONNECT);
            assert_eq!(msg["body"]["content"], "offline copy");
            assert!(msg["body"]["timestamp"].as_u64().unwrap() > 0);
            restarted.lock().unwrap().action("unpair", &args)?;
            assert!(hub(&dir).lock().unwrap().pin(id, 8)?.is_none());
            Ok(())
        })
    }

    #[test]
    fn refuses_wrong_pin() -> Result<()> {
        smol::block_on(async {
            let one = TempDir::new()?;
            let two = TempDir::new()?;
            let a = crate::identity::Identity::load(one.path())?;
            let b = crate::identity::Identity::load(two.path())?;
            let (client, server) = pair_tcp().await;
            let mut left =
                SslStream::new(a.session(b.id.clone(), Some(a.cert.to_der()?))?, client)?;
            let mut right = SslStream::new(b.session(a.id.clone(), None)?, server)?;
            let (result, _) =
                futures_util::join!(Pin::new(&mut left).connect(), Pin::new(&mut right).accept());
            assert!(result.is_err());
            Ok(())
        })
    }

    #[test]
    fn checks_target() {
        let mut msg = json!({"type":IDENTITY,"body":{"deviceId":"abcd".repeat(8),"protocolVersion":8,"targetDeviceId":"mac","targetProtocolVersion":"8"}});
        assert!(parse(&msg, "mac").is_ok());
        assert!(parse(&msg, "other").is_err());
        msg["body"]["targetProtocolVersion"] = 7.into();
        assert!(parse(&msg, "mac").is_err());
    }
}
