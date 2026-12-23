use super::{
    Config, clipboard,
    identity::{self, Identity},
};
use anyhow::{Context, Result, bail, ensure};
use omniwm_connect::{Notification, NotificationCommand};
use openssl::{base64, x509::X509};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol::channel;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const RING: &str = "kdeconnect.findmyphone.request";
pub const BATTERY: &str = "kdeconnect.battery";
pub const CONNECTIVITY: &str = "kdeconnect.connectivity_report";
pub const CONNECTIVITY_REQUEST: &str = "kdeconnect.connectivity_report.request";
pub const NOTE: &str = "kdeconnect.notification";
pub const NOTE_ACTION: &str = "kdeconnect.notification.action";
pub const NOTE_REPLY: &str = "kdeconnect.notification.reply";
pub const TELEPHONY: &str = "kdeconnect.telephony";
const INCOMING_CALL: &str = "kdeconnect.telephony.ringing";
const MISSED_CALL: &str = "kdeconnect.telephony.missedCall";
const NOTE_REQUEST: &str = "kdeconnect.notification.request";
const PAIR: &str = "kdeconnect.pair";
const PAIR_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub fn packet(kind: &str, body: Value) -> String {
    json!({"id":now().as_millis() as u64,"type":kind,"body":body}).to_string()
}

#[derive(Clone, Serialize, Deserialize)]
struct Trusted {
    name: String,
    certificate: String,
    version: u64,
}

pub struct Link {
    pub cert: X509,
    pub version: u64,
    pub tx: channel::Sender<String>,
    pub can_ring: bool,
    pub accepts_clipboard: bool,
    pub accepts_clipboard_connect: bool,
    pub address: std::net::IpAddr,
    pub supports_connectivity: bool,
    pub supports_telephony: bool,
    pub accepts_connectivity_request: bool,
    pub outgoing: bool,
    pub opened: Instant,
}

impl Link {
    fn send(&self, kind: &str, body: Value) -> Result<()> {
        self.tx
            .try_send(packet(kind, body))
            .context("connection busy or closed")
    }

    fn refresh(&self) -> Result<()> {
        for kind in ["kdeconnect.battery.request", NOTE_REQUEST] {
            self.send(kind, json!({"request":true}))?;
        }
        // Android pushes reports. Only older peers advertise the request packet.
        if self.accepts_connectivity_request {
            self.send(CONNECTIVITY_REQUEST, json!({}))?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Pairing {
    incoming: bool,
    code: String,
    #[serde(skip)]
    until: Instant,
}

impl Pairing {
    fn details(&self) -> Value {
        json!({
            "code": self.code,
            "confirmOn": if self.incoming { "mac" } else { "phone" },
            "expiresInSeconds": self.until.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64,
        })
    }
}

#[derive(Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Network {
    slot: Option<u64>,
    name: Option<String>,
    network_type: String,
    signal_strength: u64,
}

fn networks(body: &Value) -> Option<Vec<Network>> {
    let signals = body["signalStrengths"].as_object()?;
    let label = |value: &Value, limit| {
        let s: String = value
            .as_str()?
            .chars()
            .filter(|c| !c.is_control())
            .take(limit)
            .collect();
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_owned())
    };
    let mut networks: Vec<_> = signals
        .values()
        .filter_map(|signal| {
            Some(Network {
                slot: signal["slot"].as_u64().filter(|&n| n > 0),
                name: label(&signal["name"], 32),
                network_type: label(&signal["networkType"], 12)?,
                signal_strength: signal["signalStrength"].as_u64().filter(|&n| n <= 4)?,
            })
        })
        .take(4)
        .collect();
    if networks.is_empty() && !signals.is_empty() {
        return None;
    }
    networks.sort_by_key(|s| s.slot.unwrap_or(u64::MAX));
    Some(networks)
}

#[derive(Default)]
struct Device {
    name: String,
    link: Option<Link>,
    pairing: Option<Pairing>,
    battery: Option<u64>,
    charging: bool,
    networks: Option<Vec<Network>>,
    sync_on_connect: bool,
}

impl Device {
    fn link(&self) -> Result<&Link> {
        self.link.as_ref().context("device offline")
    }
}

pub struct Hub {
    pub config: Config,
    pub identity: Arc<Identity>,
    pub updates: async_broadcast::Sender<String>,
    // Keep the channel open between IPC clients without retaining old notifications.
    _idle: async_broadcast::InactiveReceiver<String>,
    pub discover: (channel::Sender<()>, channel::Receiver<()>),
    path: PathBuf,
    trust: BTreeMap<String, Trusted>,
    devices: BTreeMap<String, Device>,
    notes: Vec<Notification>,
    pub notifications: Option<channel::Sender<NotificationCommand>>,
    pub clipboard: Option<clipboard::Incoming>,
}

impl Hub {
    pub fn new(dir: PathBuf, config: Config) -> Result<Self> {
        let path = dir.join("paired.json");
        let trust: BTreeMap<String, Trusted> = if path.try_exists()? {
            serde_json::from_slice(&fs::read(&path)?)?
        } else {
            BTreeMap::new()
        };
        let devices = trust
            .iter()
            .map(|(id, t)| {
                (
                    id.clone(),
                    Device {
                        name: t.name.clone(),
                        ..Device::default()
                    },
                )
            })
            .collect();
        let (mut updates, idle) = async_broadcast::broadcast(128);
        updates.set_overflow(true);
        Ok(Self {
            config,
            identity: Arc::new(Identity::load(&dir)?),
            updates,
            _idle: idle.deactivate(),
            discover: channel::bounded(1),
            path,
            trust,
            devices,
            notes: vec![],
            notifications: None,
            clipboard: None,
        })
    }

    pub fn online(&self, id: &str) -> bool {
        self.devices.get(id).is_some_and(|d| d.link.is_some())
    }

    pub fn needs_discovery(&self) -> bool {
        self.trust.is_empty() || self.trust.keys().any(|id| !self.online(id))
    }

    pub fn pin(&self, id: &str, version: u64) -> Result<Option<Vec<u8>>> {
        let Some(peer) = self.trust.get(id) else {
            return Ok(None);
        };
        ensure!(version >= peer.version, "protocol downgrade");
        Ok(Some(base64::decode_block(&peer.certificate)?))
    }

    pub fn connect(&mut self, id: &str, name: String, link: Link) -> Result<bool> {
        if let Some(pin) = self.pin(id, link.version)? {
            ensure!(pin == link.cert.to_der()?, "certificate mismatch");
        }
        if !self.devices.contains_key(id) {
            ensure!(
                self.devices.len() - self.trust.len() < 16,
                "unpaired device limit reached"
            );
        }
        let d = self.devices.entry(id.to_owned()).or_default();
        if let Some(old) = &d.link {
            // Simultaneous TCP opens must converge on the same socket at both ends.
            let simultaneous =
                old.outgoing != link.outgoing && old.opened.elapsed() < Duration::from_secs(3);
            if (simultaneous && link.outgoing != (self.identity.id.as_str() < id))
                || old.cert.to_der()? != link.cert.to_der()?
            {
                return Ok(false);
            }
        }
        if let Some(trusted) = self.trust.get(id) {
            if trusted.name != name || trusted.version != link.version {
                let mut next = self.trust.clone();
                let updated = next.get_mut(id).unwrap();
                updated.name.clone_from(&name);
                updated.version = link.version;
                super::save(&self.path, &serde_json::to_vec_pretty(&next)?)?;
                self.trust = next;
            }
            link.refresh()?;
        }
        d.sync_on_connect =
            self.config.clipboard && self.trust.contains_key(id) && link.accepts_clipboard_connect;
        d.name = name;
        d.networks = None;
        d.link = Some(link);
        self.publish();
        Ok(true)
    }

    pub fn current(&self, id: &str, tx: &channel::Sender<String>) -> bool {
        self.devices
            .get(id)
            .and_then(|d| d.link.as_ref())
            .is_some_and(|l| l.tx.same_channel(tx))
    }

    pub fn disconnect(&mut self, id: &str) {
        self.end_ringing(id);
        if let Some(t) = self.trust.get(id) {
            self.devices.insert(
                id.to_owned(),
                Device {
                    name: t.name.clone(),
                    ..Device::default()
                },
            );
        } else {
            self.devices.remove(id);
        }
        self.notes.retain(|n| n.device != id);
        self.publish();
    }

    fn set_trust(&mut self, id: &str, paired: bool) -> Result<()> {
        let mut next = self.trust.clone();
        let d = &self.devices[id];
        if paired {
            ensure!(next.len() < 32, "paired device limit reached");
            let l = d.link()?;
            next.insert(
                id.to_owned(),
                Trusted {
                    name: d.name.clone(),
                    version: l.version,
                    certificate: base64::encode_block(&l.cert.to_der()?),
                },
            );
        } else {
            next.remove(id);
        }
        super::save(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        self.trust = next;
        if !paired {
            self.end_ringing(id);
        }
        let d = self.devices.get_mut(id).unwrap();
        d.pairing = None;
        if !paired {
            d.sync_on_connect = false;
            if self.clipboard.as_ref().is_some_and(|c| c.device == id) {
                self.clipboard = None;
            }
            self.notes.retain(|n| n.device != id);
            d.battery = None;
            d.charging = false;
            d.networks = None;
            if d.link.is_none() {
                self.devices.remove(id);
            }
        }
        self.publish();
        Ok(())
    }

    fn summary(&self) -> Value {
        let devices = self.devices.iter().map(|(id, d)| {
            let paired = self.trust.contains_key(id);
            json!({
                "id": id,
                "name": d.name,
                "online": d.link.is_some(),
                "paired": paired,
                "pairing": d.pairing,
                "battery": d.battery,
                "charging": d.charging,
                "address": d.link.as_ref().map(|link| link.address),
                "supportsConnectivity": d.link.as_ref().is_some_and(|link| link.supports_connectivity),
                "supportsTelephony": d.link.as_ref().is_some_and(|link| link.supports_telephony),
                "networks": d.networks,
                "canSendClipboard": self.config.clipboard && paired && d.link.as_ref().is_some_and(|l| l.accepts_clipboard),
                "canRing": paired && d.link.as_ref().is_some_and(|l| l.can_ring),
                "notifications": self.notes.iter().filter(|n| n.device == *id).count()
            })
        });
        Value::Array(devices.collect())
    }

    pub fn snapshot(&self) -> [String; 2] {
        [
            json!(["state", "devices", self.summary()]).to_string(),
            json!(["state", "notifications", self.notes]).to_string(),
        ]
    }

    fn publish(&self) {
        for frame in self.snapshot() {
            let _ = self.updates.try_broadcast(frame);
        }
    }

    pub fn expire(&mut self) {
        let mut changed = false;
        for d in self.devices.values_mut() {
            if d.pairing
                .as_ref()
                .is_some_and(|p| p.until <= Instant::now())
            {
                d.pairing = None;
                if let Ok(l) = d.link() {
                    let _ = l.send(PAIR, json!({"pair":false}));
                }
                changed = true;
            }
        }
        if changed {
            self.publish();
        }
    }

    pub fn action(&mut self, name: &str, args: &Value) -> Result<Value> {
        self.expire();
        match name {
            "status" => return Ok(self.summary()),
            "dismiss" | "notificationAction" | "notificationReply" => {
                self.notification_action(name, args)?;
                return Ok(json!(true));
            }
            "discover" => {
                let _ = self.discover.0.try_send(());
                return Ok(json!(true));
            }
            _ => {}
        }
        let id = args["device"].as_str().context("device ID required")?;
        let paired = self.trust.contains_key(id);
        let d = self.devices.get_mut(id).context("unknown device")?;
        match name {
            "ring" | "refresh" => {
                ensure!(paired, "not paired");
                let l = d.link()?;
                if name == "ring" {
                    ensure!(l.can_ring, "Find My Phone unavailable");
                    l.send(RING, json!({}))?;
                } else {
                    l.refresh()?;
                }
            }
            "pair" => {
                ensure!(!paired, "device already paired");
                if let Some(pending) = &d.pairing {
                    return Ok(pending.details());
                }
                let l = d.link()?;
                let ts = (l.version >= 8).then(|| now().as_secs());
                let code = identity::code(&self.identity.cert, &l.cert, ts)?;
                let mut body = json!({"pair":true});
                if let Some(ts) = ts {
                    body["timestamp"] = ts.into();
                }
                l.send(PAIR, body)?;
                let pending = Pairing {
                    incoming: false,
                    code,
                    until: Instant::now() + PAIR_TIMEOUT,
                };
                let result = pending.details();
                d.pairing = Some(pending);
                self.publish();
                return Ok(result);
            }
            "accept" => {
                let pending = d
                    .pairing
                    .as_ref()
                    .filter(|p| p.incoming)
                    .context("no incoming request")?;
                ensure!(args["code"] == pending.code, "verification code mismatch");
                self.set_trust(id, true)?;
                let l = self.devices[id].link()?;
                l.send(PAIR, json!({"pair":true}))?;
                l.refresh()?;
            }
            "reject" => {
                ensure!(d.pairing.is_some(), "no pairing request");
                d.link()?.send(PAIR, json!({"pair":false}))?;
                d.pairing = None;
                self.publish();
            }
            "unpair" => {
                ensure!(paired, "not paired");
                let tx = d.link.as_ref().map(|l| l.tx.clone());
                self.set_trust(id, false)?;
                if let Some(tx) = tx {
                    let _ = tx.try_send(packet(PAIR, json!({"pair":false})));
                }
            }
            _ => bail!("unknown action"),
        }
        Ok(json!(true))
    }

    pub fn receive(&mut self, id: &str, msg: Value) -> Result<()> {
        let b = &msg["body"];
        let kind = msg["type"].as_str().unwrap_or_default();
        let paired = self.trust.contains_key(id);
        if kind == PAIR {
            self.expire();
            let d = self.devices.get_mut(id).unwrap();
            let l = d.link()?;
            match b["pair"].as_bool() {
                Some(false) if paired => self.set_trust(id, false)?,
                Some(false) => {
                    d.pairing = None;
                    self.publish();
                }
                Some(true) if paired => {}
                Some(true) if d.pairing.as_ref().is_some_and(|p| !p.incoming) => {
                    ensure!(
                        b.get("timestamp").is_none(),
                        "simultaneous pairing requests"
                    );
                    self.set_trust(id, true)?;
                    self.devices[id].link()?.refresh()?;
                }
                Some(true) if d.pairing.is_none() => {
                    let ts = if l.version >= 8 {
                        let ts = b["timestamp"]
                            .as_u64()
                            .context("missing pairing timestamp")?;
                        ensure!(
                            ts.abs_diff(now().as_secs()) <= 1800,
                            "incorrect pairing time"
                        );
                        Some(ts)
                    } else {
                        None
                    };
                    let code = identity::code(&self.identity.cert, &l.cert, ts)?;
                    d.pairing = Some(Pairing {
                        incoming: true,
                        code,
                        until: Instant::now() + PAIR_TIMEOUT,
                    });
                    self.publish();
                }
                _ => {}
            }
        } else if paired && kind == BATTERY {
            let Some(charge) = b["currentCharge"]
                .as_i64()
                .filter(|n| (-1..=100).contains(n))
            else {
                return Ok(());
            };
            let d = self.devices.get_mut(id).unwrap();
            d.battery = u64::try_from(charge).ok();
            d.charging = charge >= 0 && b["isCharging"] == true;
            self.publish();
        } else if paired && kind == CONNECTIVITY {
            let device = self.devices.get_mut(id).unwrap();
            if let Some(report) = networks(b)
                && device.networks.as_ref() != Some(&report)
            {
                device.networks = Some(report);
                self.publish();
            }
        } else if paired
            && self.config.clipboard
            && matches!(kind, clipboard::UPDATE | clipboard::CONNECT)
        {
            if let Some(update) = clipboard::Incoming::parse(id, kind, b) {
                self.clipboard = Some(update);
            }
        } else if paired && kind == NOTE {
            self.notification(id, b);
        } else if paired && kind == TELEPHONY {
            self.telephony(id, b);
        }
        Ok(())
    }

    pub fn clipboard_targets(&mut self, changed: bool) -> Vec<String> {
        let mut targets = Vec::new();
        for (id, d) in &mut self.devices {
            let reconnect = std::mem::take(&mut d.sync_on_connect);
            if let Some(link) = &d.link
                && self.trust.contains_key(id)
                && ((changed && link.accepts_clipboard) || (!changed && reconnect))
            {
                targets.push(id.clone());
            }
        }
        targets
    }

    pub fn send_clipboard(&self, targets: &[String], text: &str, timestamp: Option<u64>) {
        for id in targets {
            if !self.trust.contains_key(id) {
                continue;
            }
            let Some(link) = self.devices.get(id).and_then(|d| d.link.as_ref()) else {
                continue;
            };
            let result = match timestamp {
                Some(t) if link.accepts_clipboard_connect => {
                    link.send(clipboard::CONNECT, json!({"content":text, "timestamp":t}))
                }
                None if link.accepts_clipboard => {
                    link.send(clipboard::UPDATE, json!({"content":text}))
                }
                _ => continue,
            };
            if result.is_err() {
                eprintln!("Clipboard send queue full or closed");
            }
        }
    }

    fn notify(&self, command: NotificationCommand) {
        if let Some(sender) = &self.notifications
            && sender.try_send(command).is_err()
        {
            eprintln!("Notification helper queue full or closed");
        }
    }

    fn notification_action(&mut self, name: &str, args: &Value) -> Result<()> {
        let identifier = args["identifier"]
            .as_str()
            .context("notification ID required")?;
        // Device IDs cannot contain '/', Android notification keys can.
        let (device, id) = identifier
            .split_once('/')
            .context("invalid notification identifier")?;
        ensure!(self.trust.contains_key(device), "device no longer paired");
        let link = self.devices.get(device).context("unknown device")?.link()?;
        let note = self
            .notes
            .iter()
            .find(|n| n.device == device && n.id == id)
            .context("notification no longer active")?;
        match name {
            "dismiss" => {
                ensure!(note.clearable, "notification cannot be dismissed");
                link.send(NOTE_REQUEST, json!({"cancel": id}))?;
                self.remove_notification(device, id);
            }
            "notificationAction" => {
                let action = args["action"].as_str().context("action required")?;
                ensure!(
                    note.actions.iter().any(|a| a == action),
                    "action unavailable"
                );
                link.send(NOTE_ACTION, json!({"key":id,"action":action}))?;
            }
            "notificationReply" => {
                let reply_id = note.reply_id.as_deref().context("reply unavailable")?;
                ensure!(args["requestReplyId"] == reply_id, "stale reply");
                let message = args["message"].as_str().context("reply required")?;
                ensure!(
                    !message.trim().is_empty() && message.len() <= 8192,
                    "invalid reply length"
                );
                link.send(
                    NOTE_REPLY,
                    json!({"requestReplyId":reply_id,"message":message}),
                )?;
            }
            _ => bail!("unknown notification action"),
        }
        Ok(())
    }

    fn remove_notification(&mut self, device: &str, id: &str) {
        let count = self.notes.len();
        self.notes.retain(|n| n.device != device || n.id != id);
        self.notify(NotificationCommand::Remove(format!("{device}/{id}")));
        // Android can echo isCancel after a local dismissal.
        if self.notes.len() != count {
            self.publish();
            let event = json!(["event", "cancel", {"device":device,"id":id}]);
            let _ = self.updates.try_broadcast(event.to_string());
        }
    }

    fn end_ringing(&mut self, device: &str) {
        if self
            .notes
            .iter()
            .any(|n| n.device == device && n.id == INCOMING_CALL)
        {
            self.remove_notification(device, INCOMING_CALL);
        }
    }

    fn telephony(&mut self, device: &str, b: &Value) {
        // Android sends the string "true" as well as the protocol's boolean.
        let cancelled = b["isCancel"] == true || b["isCancel"] == "true";
        let (id, label) = match b["event"].as_str() {
            Some("ringing") if !cancelled => (INCOMING_CALL, "Incoming Call"),
            Some("ringing" | "talking") => return self.end_ringing(device),
            Some("missedCall") if cancelled => {
                return self.remove_notification(device, MISSED_CALL);
            }
            Some("missedCall") => {
                self.end_ringing(device);
                (MISSED_CALL, "Missed Call")
            }
            _ => return,
        };
        let caller = ["contactName", "phoneNumber"]
            .into_iter()
            .filter_map(|key| b[key].as_str())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("Unknown caller");
        self.post_notification(Notification {
            id: id.into(),
            device: device.into(),
            app: label.into(),
            title: caller[..caller.floor_char_boundary(256)].into(),
            text: self.devices[device].name.clone(),
            clearable: false,
            silent: false,
            actions: vec![],
            reply_id: None,
        });
    }

    fn notification(&mut self, device: &str, b: &Value) {
        let Some(id) = b["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024)
        else {
            return;
        };
        if matches!(id, INCOMING_CALL | MISSED_CALL) {
            return;
        }
        if b["isCancel"] == true {
            self.remove_notification(device, id);
            return;
        }
        let field = |key: &str, default: &str, len: usize| {
            let s = b[key].as_str().filter(|s| !s.is_empty()).unwrap_or(default);
            s[..s.floor_char_boundary(len)].to_owned()
        };
        // Keep exact titles: Android uses them as keys, not just display labels.
        let mut actions = Vec::new();
        // Leave room for all fields and worst-case JSON escaping in a 64 KiB IPC frame.
        let mut budget = 6144;
        if let Some(items) = b["actions"].as_array() {
            for title in items.iter().filter_map(Value::as_str) {
                if title.trim().is_empty()
                    || title.len() + 3 > budget
                    || title.contains('\0')
                    || actions.iter().any(|a| a == title)
                {
                    continue;
                }
                budget -= title.len() + 3;
                actions.push(title.to_owned());
            }
        }
        self.post_notification(Notification {
            device: device.into(),
            id: id.into(),
            app: field("appName", &self.devices[device].name, 128),
            title: field("title", "", 256),
            text: field("text", b["ticker"].as_str().unwrap_or_default(), 2048),
            silent: b["silent"] == true,
            clearable: b["isClearable"] == true,
            actions,
            reply_id: b["requestReplyId"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.contains('\0'))
                .map(str::to_owned),
        });
    }

    fn post_notification(&mut self, note: Notification) {
        if self.notes.contains(&note) {
            return;
        }
        if self.notifications.is_some() && !note.silent {
            self.notify(NotificationCommand::Show(note.clone(), self.config.sound));
        }
        let event = json!(["event", "notification", note]);
        // A missed call is a one-shot event with no corresponding Android notification key.
        if note.id != MISSED_CALL {
            self.notes
                .retain(|n| n.device != note.device || n.id != note.id);
            self.notes.insert(0, note);
            self.notes.truncate(64);
            while serde_json::to_vec(&self.notes).unwrap().len() > 64000 {
                self.notes.pop();
            }
            self.publish();
        }
        let _ = self.updates.try_broadcast(event.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_banners_follow_android_call_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut hub = Hub::new(dir.path().into(), Config::default())?;
        let (tx, rx) = channel::unbounded();
        hub.notifications = Some(tx);
        let incoming = json!({"type":TELEPHONY, "body":{
            "event":"ringing","contactName":"Alex","phoneNumber":"555"
        }});
        hub.receive("phone", incoming.clone())?;
        assert!(rx.is_empty());
        hub.devices.insert(
            "phone".into(),
            Device {
                name: "Pixel".into(),
                ..Device::default()
            },
        );
        hub.trust.insert(
            "phone".into(),
            Trusted {
                name: "Pixel".into(),
                certificate: String::new(),
                version: 8,
            },
        );
        for end in [
            json!({"event":"talking"}),
            json!({"event":"ringing","isCancel":"true"}),
            json!({"event":"ringing","isCancel":true}),
        ] {
            hub.receive("phone", incoming.clone())?;
            hub.receive("phone", incoming.clone())?;
            assert!(matches!(rx.try_recv()?, NotificationCommand::Show(n, false)
                if n.app == "Incoming Call" && n.title == "Alex" && n.text == "Pixel" && !n.clearable));
            assert_eq!(hub.notes.len(), 1);
            hub.receive("phone", json!({"type":TELEPHONY,"body":end}))?;
            assert!(matches!(rx.try_recv()?, NotificationCommand::Remove(id)
                if id == format!("phone/{INCOMING_CALL}")));
            assert!(hub.notes.is_empty() && rx.is_empty());
        }
        hub.receive(
            "phone",
            json!({"type":TELEPHONY,"body":{
                "event":"missedCall","contactName":" ","phoneNumber":"555"
            }}),
        )?;
        assert!(matches!(rx.try_recv()?, NotificationCommand::Show(n, _)
            if n.app == "Missed Call" && n.title == "555"));
        assert!(hub.notes.is_empty());
        hub.receive(
            "phone",
            json!({"type":TELEPHONY,"body":{"event":"ringing"}}),
        )?;
        assert!(
            matches!(rx.try_recv()?, NotificationCommand::Show(n, _) if n.title == "Unknown caller")
        );
        hub.disconnect("phone");
        assert!(matches!(rx.try_recv()?, NotificationCommand::Remove(_)));
        assert!(hub.notes.is_empty());
        Ok(())
    }

    #[test]
    fn report_distinguishes_no_service_from_unavailable_data() {
        let data = json!({"signalStrengths":{
            "1":{"networkType":"5G","signalStrength":4,"slot":2},
            "2":{"networkType":"Unknown","signalStrength":0,"slot":1,"name":"Mobile"},
            "3":{"networkType":"LTE","signalStrength":7},
            "4":{"networkType":"HSPA","signalStrength":3}
        }});
        let signals = networks(&data).unwrap();
        assert_eq!(signals.len(), 3);
        assert_eq!(signals[0].name.as_deref(), Some("Mobile"));
        assert_eq!(signals[0].signal_strength, 0);
        assert_eq!(signals[1].network_type, "5G");
        assert_eq!(signals[2].slot, None);
        assert_eq!(networks(&json!({"signalStrengths":{}})), Some(vec![]));
        assert_eq!(networks(&json!({"signalStrengths":{"1":false}})), None);
        assert_eq!(networks(&json!({})), None);
    }
}
