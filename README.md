# OmniWM Connect

A background KDE Connect client written in Rust for macOS 26 and later. It connects to your Android phone over the local network, mirrors notifications to Notification Center and IPC, optionally syncs clipboard text, reports battery and mobile network status, and can ring a misplaced phone. The daemon has no windows, Dock icon, or menu bar item. It uses NSPasteboard for clipboard sync without starting NSApplication.

The optional [OmniWM widget](omniwm/omniwm-connect) provides a menu bar interface. Its provider, `omniwm-connect`, doubles as a command-line client. Only the CLI’s `menu` command requires OmniWM.

## Installation

Requires Apple Silicon and macOS 26 or later. Quit Soduto and disable its automatic startup to free UDP port 1716. If you previously used the standalone LaunchAgent, follow the migration steps below first.

```sh
brew install mishamyrt/tap/omniwm-connect
brew services start omniwm-connect
omniwm-connect status
```

Run the service as your macOS user, without `sudo`. It starts at login. Allow local network access and notifications when prompted. Install the optional [OmniWM widget](#omniwm) separately.

```sh
brew services info omniwm-connect
tail -f "$(brew --prefix)/var/log/omniwm-connect.log"
```

To update, run `brew upgrade omniwm-connect` followed by `brew services restart omniwm-connect`. To stop the daemon and disable automatic startup, run `brew services stop omniwm-connect`.

### Migrating from the standalone LaunchAgent

Stop the old agent before starting the Homebrew service. Move its plist and binaries outside the login and executable paths. Keep `~/.config/omniwm-connect` intact to preserve settings and paired devices.

```sh
backup=$(mktemp -d "$HOME/omniwm-connect-backup.XXXXXXXX")
launchctl bootout "gui/$(id -u)/co.myrt.omniwm-connect"
mv "$HOME/Library/LaunchAgents/co.myrt.omniwm-connect.plist" "$backup/"
mv "$HOME/.local/bin/omniwm-connect-daemon" "$backup/"
mv "$HOME/.local/bin/omniwm-connect" "$backup/"
mv "$HOME/Library/Application Support/omniwm-connect.noindex/OmniWM Connect.app" "$backup/notification-helper"
```

Install with Homebrew, then update the widget link below. The helper keeps its bundle ID and ships inside Homebrew’s `libexec` directory. It does not need a copy in Applications.

## Pairing

1. Connect the phone and Mac to the same network. Open KDE Connect on Android and allow discovery on this network. Grant notification access and enable the battery, notification sharing, and Find My Phone plugins.
2. Run `omniwm-connect discover`, wait a few seconds, then run `omniwm-connect status`. Copy the phone's `id`.
3. Run `omniwm-connect pair DEVICE_ID`. Compare the eight-character code with the one on the phone. Accept the request on the phone only if they match. The request expires after 30 seconds.
4. Run `omniwm-connect status` again. Both `paired` and `online` should be `true`. If `canRing` is also `true`, use `omniwm-connect ring DEVICE_ID` to ring the phone. A successful response means the daemon queued the request. The protocol provides no confirmation that the phone played a sound.

If you see no pairing notification, open KDE Connect on the phone and select your Mac. Check that Android allows KDE Connect itself to show notifications. Running `pair DEVICE_ID` again while a request is pending shows the same code, the remaining time, and which device must confirm (`confirmOn`). It neither resends the request nor extends the deadline. To cancel it, run `omniwm-connect reject DEVICE_ID`.

You can also start pairing from the phone. On the Mac, run `omniwm-connect watch`, verify `pairing.code`, then run `omniwm-connect accept DEVICE_ID CODE`. Use `reject DEVICE_ID` to decline a request or `unpair DEVICE_ID` to remove a pairing. If the phone is offline when you unpair, remove the pairing on the phone as well.

The daemon generates its own key pair. Pair again when switching from Soduto.

## Notifications

Homebrew runs the standalone daemon. It starts the helper only to show or remove notifications, sending batches over a private pipe. The helper exits after processing each batch. macOS launches it again when you choose a notification action.

When upgrading from the old helper (`co.myrt.kdeconnect-daemon`), allow notifications once for the new helper (`co.myrt.omniwm-connect.notifications`). If System Settings → Notifications lists OmniWM Connect twice, choose the entry with the blue phone icon.

Hover over an Android notification on the Mac and open **Options**. If only one action is available, macOS may show it directly. The phone must be connected and the notification must still be active.

- **Reply** opens a native text field when Android offers a quick reply. Type your message and choose **Send**.
- Android actions such as **Mark as Read** and **Archive** keep their original labels and run on the phone. KDE Connect may omit actions that open an Android activity. Only the phone decides whether an action clears the notification.
- **Hide** dismisses a clearable notification on both devices. An Android button with the same name is labeled **Hide (Android)**.

The standard close button dismisses the notification on the Mac only. Dismissing a notification on Android also removes it from the Mac. Notifications marked `silent` appear only over IPC, so reconnecting does not replay old banners. macOS selects the banner icon from the notification helper. Individual Android app icons are currently unsupported.

The daemon keeps notification text in memory. Local IPC clients running as the same user, including the widget, receive this text. macOS may keep delivered notifications in Notification Center.

### Phone calls

Enable **Telephony notifier** for this Mac in KDE Connect on Android. Allow **Phone** and **Call logs**. **Contacts** is optional for caller names. In `omniwm-connect status`, `supportsTelephony` reports whether the connected device advertises call events. It cannot confirm Android permissions.

An incoming cellular call shows the caller's name, phone number or **Unknown caller**. The banner disappears when the call is answered, ends or the phone disconnects. A missed call produces a separate alert. These alerts follow `system_notifications` and `sound`. Messenger calls depend on what each app shares through ordinary notifications.

## Clipboard

Set `clipboard = true` in `~/.config/omniwm-connect/config.toml` and run `brew services restart omniwm-connect`. Enable the **Clipboard** plugin in KDE Connect on Android. Allow paste access on the Mac if prompted.

- **Mac to Android** — Copy text and paste it on the phone. The daemon checks for changes every half second. In `omniwm-connect status`, `canSendClipboard` indicates that sync is enabled and a paired, connected peer advertises clipboard support.
- **Android to Mac** — Copy text on the phone. If it does not appear automatically, open KDE Connect, select the Mac and tap **Send clipboard**. Android 10 and later restrict background clipboard access.

The daemon shares plain text up to 64 KiB with all paired devices that support it. It skips files, images, empty items, and Mac items marked concealed, transient, or auto-generated. **Unmarked passwords and codes can still be shared.** Clipboard text stays out of logs, IPC, and stored settings.

The daemon skips the Mac clipboard contents present at startup. When reconnecting, it can send the latest local copy made since startup with its timestamp. It ignores stale connection updates and gives a simultaneous local copy priority. Text received from a phone is never echoed back.

## OmniWM

Link the installed widget into your shell. The link follows Homebrew upgrades. If you have a custom widget directory at this path, move it aside first.

```sh
mkdir -p "$HOME/.config/omniwm/shell/widgets"
ln -sfn "$(brew --prefix omniwm-connect)/libexec/omniwm-connect" "$HOME/.config/omniwm/shell/widgets/omniwm-connect"
```

OmniWM renders the bar and Compact popout from Luau. On OmniWM 0.9.5, the two views share a provider through the profile's island root. **This uses the slot normally occupied by Focus Ribbon.** Dynamic Island can stay disabled. If you already use another island root, the two roots cannot run together in this profile.

In `~/.config/omniwm/shell/shell.luau`, add `"omniwm-connect"` to `profiles.default.trailing`, replacing `"status-item@soduto"` if present. Add this field inside the same `default` table.

```luau
island = {
    root = "omniwm-connect",
    components = { { id = "phone", widget = "omniwm-connect" } },
},
```

Approve the provider in OmniWM. Updates to the widget package may require a new approval.

The phone icon shows connection and charging status. It warns at 20% or below when unplugged. The charging icon changes at 80%.

- Hover to see network details and the latest notification.
- Click to see the phone's name, battery level, local IP address, and status of each SIM. Choose **Ring Phone**, **Refresh**, or **Open Settings** to ring the phone, request fresh data, or open `config.toml`.
- Right-click to ring the phone immediately.
- If no phone is connected, click the disconnected icon to search for devices. If the provider cannot reach the daemon, hover over the icon for details.

The open panel updates as the phone reports changes. To toggle it from the terminal, run `omniwm-connect menu DEVICE_ID` with OmniWM IPC enabled and `omniwmctl` on your `PATH`.

### Mobile network

Enable connectivity reporting in the KDE Connect plugins on Android and grant access to phone status. Android sends reports when it connects and when connectivity changes. **Refresh** also requests a report from clients that support explicit requests.

In `status` and IPC, `address` holds the phone's local IP address. The `networks` array lists up to four SIMs with the network type (`networkType`), signal strength (`signalStrength`, 0–4), and, when available, the name (`name`) and slot number (`slot`). A value of `null` means no report has arrived. An empty array means the phone reported no active SIMs.

## Configuration and data

On first launch the daemon creates [config.toml](config.example.toml) in `~/.config/omniwm-connect`. Run `brew services restart omniwm-connect` after editing it.

| Setting | Purpose |
| --- | --- |
| `device_name` | Mac name shown in KDE Connect, up to 32 characters |
| `system_notifications` | Show new notifications in macOS. IPC remains available when disabled |
| `clipboard` | Sync plain text with paired devices. Disabled by default |
| `sound` | Play the default system sound for notifications |
| `broadcast` | Send IPv4 broadcast announcements |
| `mdns` | Advertise and discover `_kdeconnect._udp.local.` services |
| `hosts` | Additional discovery addresses, such as `["192.168.1.25"]` |
| `udp_port` | Discovery port. Keep 1716 for Android and use other ports for isolated tests |

The TCP server picks an available port from 1716 through 1764. Network client isolation can prevent the phone and Mac from reaching each other. If broadcasts are blocked, add the phone's IP address to `hosts`.

The daemon stores the Mac's private key and certificate in `identity.pem` and paired device certificates in `paired.json`. Keep this directory private. To use a different directory, set `OMNIWM_CONNECT_HOME` for both processes and give the directory mode `0700`. The daemon checks the peer certificate on reconnection. If reinstalling KDE Connect on Android changes the certificate, remove the old pairing and pair again.

## IPC

The Unix socket at `~/.config/omniwm-connect/ipc.sock` has mode `0600`. Each line contains a JSON array of up to 64 KiB including the newline. Clients receive initial `devices` and `notifications` snapshots followed by updates and events. When run without arguments, the provider forwards these messages to stdout, accepts commands on stdin, and adds a `connected` state. On disconnect it clears its state and reconnects without replaying commands.

```jsonl
["state","devices",[{"id":"DEVICE_ID","name":"Phone","online":true,"paired":true,"pairing":null,"battery":61,"charging":true,"address":"192.168.1.25","supportsConnectivity":true,"supportsTelephony":true,"networks":[{"networkType":"LTE","signalStrength":3,"name":"Mobile","slot":1}],"canSendClipboard":false,"canRing":true,"notifications":0}]]
["state","notifications",[]]
["action","r42","ring",{"device":"DEVICE_ID"}]
["result","r42",true,true]
["event","notification",{"device":"DEVICE_ID","id":"123","app":"Chat","title":"Alex","text":"Hello","silent":false,"clearable":true,"actions":["Mark as Read"],"requestReplyId":"REPLY_ID"}]
["action","a1","notificationAction",{"identifier":"DEVICE_ID/123","action":"Mark as Read"}]
["action","a2","notificationReply",{"identifier":"DEVICE_ID/123","requestReplyId":"REPLY_ID","message":"Hello!"}]
["event","cancel",{"device":"DEVICE_ID","id":"123"}]
```

`status` and `discover` take an empty object. `pair`, `reject`, `unpair`, `ring`, and `refresh` require a `device` field. `accept` requires both `device` and `code`. The notification helper sends `dismiss` with `identifier` set to `DEVICE_ID/NOTIFICATION_ID`. The daemon checks that the device is paired and online and that the notification is active and clearable. On failure the third response field is `false` and the fourth contains an error message.

The optional `actions` and `requestReplyId` fields describe available actions. Use the exact action label or current reply ID. The daemon rejects unknown actions, stale reply IDs, blank replies and replies longer than 8,192 UTF-8 bytes. A successful response means the packet was queued for the phone. Replies are never replayed on reconnect.

While the phone rings, the notification snapshot includes `kdeconnect.telephony.ringing`. Missed calls emit a `notification` event with ID `kdeconnect.telephony.missedCall` without increasing the active notification count.

The notification snapshot holds up to 64 entries across all devices, limited to 64,000 bytes of JSON. The `text` field holds up to 2,048 UTF-8 bytes. The `clearable` field indicates whether Android allows dismissal. When a phone disconnects, the daemon clears its data and requests it again on reconnection.

## Development

Use Xcode 26 or later, the stable Rust toolchain, Python 3 and Homebrew on Apple Silicon. The build uses Xcode’s `actool` to compile [AppIcon.icon](packaging/AppIcon.icon) and Cargo builds OpenSSL from source.

`make install` builds and installs the current checkout through the local tap `local/omniwm-connect`. Run `brew services restart omniwm-connect` after rebuilding. Local builds use ad hoc signing by default. To switch from the local tap to a published release, run the following after the first release is available.

```sh
brew services stop omniwm-connect
brew uninstall local/omniwm-connect/omniwm-connect
brew untap local/omniwm-connect
brew install mishamyrt/tap/omniwm-connect
brew services start omniwm-connect
```

- `make build` builds the daemon, provider and notification helper and signs the helper app in `target/release`.
- `make check` checks formatting, runs Clippy and Rust tests, and validates the plist files.
- `luau tests/widget.luau` checks the bar, panel, and action targets with simulated phone data.
- `make smoke` tests the daemon with temporary settings and an independent KDE Connect peer on localhost using protocol versions 7 and 8. It requires Python 3 and the OpenSSL CLI. Broadcasts, mDNS, and macOS notifications are disabled.
- `python3 tests/smoke.py --prefix "$(brew --prefix omniwm-connect)"` runs the same tests against the installed package.
- Add `--notification-action` to the smoke test to check a native action interactively. Choose **Hide**, **Mark as Read** or **Reply** with `OK` on the test banner within two minutes. The test uses its own IPC socket and checks the packet received by the simulated phone and the notification count.
- `cargo run` starts the daemon in a terminal. To enable system notifications, pass the path to the packaged helper executable as the first argument, as the Homebrew service does. Stop the service before running a foreground copy.

The network implementation supports versions 7 and 8 of the [KDE Connect protocol](https://github.com/KDE/kdeconnect-meta/blob/master/protocol.md). The widget uses the [OmniWM provider protocol](https://github.com/OmniNull/OmniWM/blob/ecc0cf6de/website/src/content/docs/omnishell/reference/providers.mdx).

## Releases

[GitHub Actions](.github/workflows/ci.yml) builds and tests on macOS arm64 for branch pushes and pull requests. Tags matching `vX.Y.Z` must match the package version in `Cargo.toml` and the locked build in `Cargo.lock`. Set these repository secrets before pushing a release tag.

| Secret | Value |
| --- | --- |
| `OMNIWM_CONNECT_SIGNING_CERTIFICATE` | Base64-encoded password-protected PKCS#12 export of the self-signed code signing certificate and private key |
| `OMNIWM_CONNECT_SIGNING_CERTIFICATE_PASSWORD` | Password for the PKCS#12 file |
| `HOMEBREW_TAP_TOKEN` | Fine-grained token with Contents read/write access to the `main` branch of `mishamyrt/homebrew-tap` |

Export the certificate and key as a `.p12` from Keychain Access. Copy the encoded value with `base64 -i /path/to/signing.p12 | pbcopy`. Keep the same signing identity across releases and keep the exported key outside the repository. For OpenSSL 3 exports, rcodesign 0.29.0 needs the compatible PKCS#12 format produced by `openssl pkcs12 -export -legacy`.

After committing the version change and updating the lockfile, push the commit and tag together.

```sh
tag="v$(make -s version)"
git tag "$tag"
git push --atomic origin HEAD "refs/tags/$tag"
```

The workflow signs the daemon, provider and notification app using rcodesign without timestamping or notarization. It verifies all architectures and signatures, installs the package in a local tap, runs `brew test`, and publishes `omniwm-connect_vX.Y.Z_darwin_arm64.tar.gz` and `SHA256SUMS`. It generates `Formula/omniwm-connect.rb` from the published archive and pushes it to the tap. Rerunning the publish job reuses the release assets.
