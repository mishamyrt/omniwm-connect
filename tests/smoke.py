"""Loopback KDE Connect peer. Uses the macOS UI only with --notification-action."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile
import time
import uuid


DAEMON = "target/release/omniwm-connect-daemon"
HELPER = "target/release/OmniWM Connect.app/Contents/MacOS/omniwm-connect-notify"
CLI = "target/release/omniwm-connect"
LOCAL = "127.0.0.1"


def packet(kind, **body):
    return (json.dumps({"id": 0, "type": "kdeconnect." + kind, "body": body}) + "\n").encode()


def public_key(cert):
    pem = subprocess.check_output(["openssl", "x509", "-pubkey", "-noout"], input=cert)
    return subprocess.check_output(["openssl", "pkey", "-pubin", "-outform", "DER"], input=pem)


def exercise(directory, listener, udp_port, env, device, version, notification_action):
    def cli(*args):
        return json.loads(subprocess.check_output([CLI, *args], env=env, timeout=6))

    identity = dict(deviceName="Test phone", deviceId=device, protocolVersion=version,
                    deviceType="phone", incomingCapabilities=["kdeconnect.findmyphone.request",
                        "kdeconnect.connectivity_report.request", "kdeconnect.notification.request",
                        "kdeconnect.notification.action", "kdeconnect.notification.reply"],
                    outgoingCapabilities=["kdeconnect.battery", "kdeconnect.connectivity_report",
                                          "kdeconnect.notification", "kdeconnect.telephony"])
    hello = packet("identity", **identity, tcpPort=listener.getsockname()[1])
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
        for _ in range(25):
            udp.sendto(hello, (LOCAL, udp_port))
            try:
                conn, _ = listener.accept()
                break
            except socket.timeout:
                pass
        else:
            raise TimeoutError("no response to UDP discovery")
    with conn:
        conn.settimeout(5)
        plain = b""
        while not plain.endswith(b"\n"):
            byte = conn.recv(1)
            assert byte
            plain += byte
        local = json.loads(plain)["body"]
        assert local["targetDeviceId"] == device
        assert "kdeconnect.telephony" in local["incomingCapabilities"]
        assert {"kdeconnect.notification.action", "kdeconnect.notification.reply"} <= set(local["outgoingCapabilities"])
        for direction in ("incomingCapabilities", "outgoingCapabilities"):
            assert not any(kind.startswith("kdeconnect.clipboard") for kind in local[direction])
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        tls.check_hostname = False
        tls.load_verify_locations(cafile=str(directory / "identity.pem"))
        tls.load_cert_chain(directory / "phone.crt", directory / "phone.key")
        tls.maximum_version = ssl.TLSVersion.TLSv1_2
        with tls.wrap_socket(conn) as channel, channel.makefile("rb") as stream:
            def read(kind):
                msg = json.loads(stream.readline())
                assert msg["type"] == "kdeconnect." + kind, msg
                return msg["body"]

            if version == 8:
                channel.sendall(packet("identity", **identity))
                assert read("identity")["deviceId"] == local["deviceId"]
            for _ in range(30):
                if cli("status"):
                    break
                time.sleep(0.05)
            code = cli("pair", device)["code"]
            request = read("pair")
            repeated = cli("pair", device)
            assert repeated["code"] == code and repeated["confirmOn"] == "phone"
            assert 0 < repeated["expiresInSeconds"] <= 30
            keys = sorted([public_key((directory / f).read_bytes())
                           for f in ("identity.pem", "phone.crt")], reverse=True)
            assert ("timestamp" in request) == (version == 8)
            data = b"".join(keys) + str(request.get("timestamp", "")).encode()
            assert code == hashlib.sha256(data).hexdigest()[:8].upper()
            channel.sendall(packet("pair", pair=True))
            assert read("battery.request")["request"]
            assert read("notification.request")["request"]
            assert read("connectivity_report.request") == {}
            sim = dict(name="Test", slot=1, networkType="LTE", signalStrength=3)
            channel.sendall(packet("connectivity_report", signalStrengths={"7": sim}))
            channel.sendall(packet("battery", currentCharge=61, isCharging=True))
            key = "test/123"
            channel.sendall(packet("notification", id=key, appName="OmniWM Connect · Test",
                                   text="Notification actions", isClearable=True,
                                   actions=["Mark as Read", "Mute", "Archive"], requestReplyId="test-reply"))
            for _ in range(30):
                status = cli("status")[0]
                if status["notifications"] == 1:
                    break
                time.sleep(0.05)
            assert status["paired"] and status["charging"] and status["battery"] == 61
            assert status["notifications"] == 1
            assert status["networks"] == [sim] and status["supportsConnectivity"]
            assert status["supportsTelephony"]
            assert status["address"] == LOCAL
            if notification_action:
                print("Choose Hide, Mark as Read or Reply with 'OK' on the test notification.", flush=True)
                channel.settimeout(120)
                try:
                    action = json.loads(stream.readline())
                    expected = {
                        "kdeconnect.notification.request": {"cancel": key},
                        "kdeconnect.notification.action": {"key": key, "action": "Mark as Read"},
                        "kdeconnect.notification.reply": {"requestReplyId": "test-reply", "message": "OK"},
                    }
                    assert action["body"] == expected[action["type"]]
                    assert cli("status")[0]["notifications"] == int("cancel" not in action["body"])
                    print("Received", action["type"], flush=True)
                finally:
                    channel.settimeout(5)
                    channel.sendall(packet("notification", id=key, isCancel=True))
            assert cli("ring", device)
            read("findmyphone.request")
            assert cli("unpair", device)
            assert not read("pair")["pair"]
            channel.unwrap()


def run(version, notification_action=False):
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket() as listener:
        directory = Path(tmp)
        env = dict(os.environ, OMNIWM_CONNECT_HOME=tmp)
        device = uuid.uuid4().hex
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                        "-subj", "/CN=" + device, "-keyout", "phone.key", "-out", "phone.crt"],
                       cwd=tmp, stderr=subprocess.DEVNULL, check=True)
        for port in range(1764, 1716, -1):
            try:
                listener.bind((LOCAL, port))
                break
            except OSError:
                continue
        else:
            raise RuntimeError("no free TCP port")
        listener.listen()
        listener.settimeout(0.2)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.bind((LOCAL, 0))
            udp_port = sock.getsockname()[1]
        (directory / "config.toml").write_text(
            f"udp_port = {udp_port}\nbroadcast = false\nmdns = false\n"
            f"system_notifications = {str(notification_action).lower()}\nsound = false\n"
        )
        with subprocess.Popen([DAEMON, HELPER], env=env) as daemon:
            try:
                exercise(directory, listener, udp_port, env, device, version, notification_action)
            finally:
                daemon.terminate()
                daemon.wait(timeout=5)
        assert daemon.returncode == 0
        assert not (directory / "ipc.sock").exists()
        print(f"Loopback smoke test passed (protocol v{version})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--notification-action", action="store_true")
    parser.add_argument("--prefix", type=Path, help="Test the installed Homebrew package")
    args = parser.parse_args()
    if args.prefix:
        CLI = args.prefix / "bin/omniwm-connect"
        DAEMON = args.prefix / "libexec/omniwm-connect-daemon"
        HELPER = args.prefix / "libexec/OmniWM Connect.app/Contents/MacOS/omniwm-connect-notify"
    run(8, args.notification_action)
    if not args.notification_action:
        run(7)
