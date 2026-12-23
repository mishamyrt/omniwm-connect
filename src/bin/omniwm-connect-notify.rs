use anyhow::{Result, bail, ensure};
use asynchronous_codec::Framed;
use block2::{DynBlock, RcBlock};
use futures_util::{SinkExt, StreamExt};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{Bool, ProtocolObject},
};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol,
    NSPoint, NSSet, NSString, ns_string,
};
use objc2_user_notifications::{
    UNAuthorizationOptions as Options, UNMutableNotificationContent, UNNotification,
    UNNotificationAction, UNNotificationActionOptions, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationPresentationOptions as Presentation,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSound,
    UNTextInputNotificationAction, UNTextInputNotificationResponse,
    UNUserNotificationCenter as Center, UNUserNotificationCenterDelegate,
};
use omniwm_connect::{Notification, NotificationCommand, home, ipc_codec, timeout};
use serde_json::{Value, json};
use smol::net::unix::UnixStream;
use std::{
    collections::{BTreeMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    ptr::NonNull,
    sync::mpsc::{self, Sender},
    time::Duration,
};

async fn send_action(socket: PathBuf, name: &str, args: Value) -> Result<()> {
    let mut ipc = Framed::new(UnixStream::connect(socket).await?, ipc_codec());
    ipc.send(json!(["action", "notification", name, args]).to_string())
        .await?;
    while let Some(line) = ipc.next().await {
        let reply: Value = serde_json::from_str(&line?)?;
        if reply[0] == "result" && reply[1] == "notification" {
            ensure!(
                reply[2] == true,
                "{}",
                reply[3].as_str().unwrap_or("notification action failed")
            );
            return Ok(());
        }
    }
    bail!("daemon disconnected")
}

fn respond(response: &UNNotificationResponse) -> Result<()> {
    let request = response.notification().request();
    let info = request.content().userInfo();
    let value = |key| {
        info.objectForKey(key)
            .and_then(|v| v.downcast::<NSString>().ok())
            .map(|s| s.to_string())
    };
    let action = response.actionIdentifier().to_string();
    let mut args = json!({"identifier":request.identifier().to_string()});
    let name = match action.as_str() {
        "android.dismiss" => "dismiss",
        "android.reply" => {
            let Some(input) = response.downcast_ref::<UNTextInputNotificationResponse>() else {
                return Ok(());
            };
            args["message"] = json!(input.userText().to_string());
            args["requestReplyId"] = json!(value(ns_string!("requestReplyId")));
            "notificationReply"
        }
        _ => {
            let Some(title) = action.strip_prefix("android.action.") else {
                return Ok(());
            };
            args["action"] = json!(title);
            "notificationAction"
        }
    };
    // Launch Services doesn't inherit the sending daemon's environment.
    let socket = value(ns_string!("socket"))
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("ipc.sock"));
    smol::block_on(timeout(
        Duration::from_secs(3),
        send_action(socket, name, args),
    ))?
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The notification center
    // may call us on a background queue, so the only ivar is a thread-safe sender.
    #[unsafe(super = NSObject)]
    #[ivars = Sender<()>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn respond(&self, _: &Center, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
            if let Err(e) = respond(response) {
                eprintln!("Cannot perform Android notification action: {e}");
            }
            done.call(());
            let _ = self.ivars().send(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(&self, _: &Center, _: &UNNotification, done: &DynBlock<dyn Fn(Presentation)>) {
            done.call((Presentation::Banner | Presentation::List | Presentation::Sound,));
        }
    }
);

fn register(sender: Sender<()>) -> Retained<Delegate> {
    let receiver = Delegate::alloc().set_ivars(sender);
    // SAFETY: NSObject's designated initializer, with all Rust ivars initialized.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(receiver), init] };
    let center = Center::currentNotificationCenter();
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    delegate
}

fn category_id(note: &Notification) -> Option<String> {
    if note.actions.is_empty() && note.reply_id.is_none() {
        return note.clearable.then(|| "android.clearable".into());
    }
    let mut hash = DefaultHasher::new();
    (&note.actions, note.reply_id.is_some(), note.clearable).hash(&mut hash);
    Some(format!("android.{:016x}", hash.finish()))
}

fn category(id: &str, note: &Notification) -> Retained<UNNotificationCategory> {
    let options = UNNotificationActionOptions::AuthenticationRequired;
    let mut actions = Vec::new();
    if note.reply_id.is_some() {
        actions.push(UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
            ns_string!("android.reply"), ns_string!("Reply"), options, ns_string!("Send"), ns_string!("Reply…"),
        ).into_super());
    }
    for title in &note.actions {
        let label = match title.as_str() {
            "Hide" if note.clearable => "Hide (Android)",
            "Reply" if note.reply_id.is_some() => "Reply (Android)",
            _ => title,
        };
        actions.push(UNNotificationAction::actionWithIdentifier_title_options(
            &NSString::from_str(&format!("android.action.{title}")),
            &NSString::from_str(label),
            options,
        ));
    }
    if note.clearable {
        actions.push(UNNotificationAction::actionWithIdentifier_title_options(
            ns_string!("android.dismiss"),
            ns_string!("Hide"),
            options,
        ));
    }
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(id),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    )
}

fn register_categories(batch: &[NotificationCommand]) -> Result<()> {
    let mut new = BTreeMap::new();
    for command in batch {
        if let NotificationCommand::Show(note, _) = command
            && let Some(id) = category_id(note)
        {
            new.entry(id).or_insert_with(|| note.clone());
        }
    }
    if new.is_empty() {
        return Ok(());
    }

    // setNotificationCategories replaces the entire set, including menus on older banners.
    let center = Center::currentNotificationCenter();
    let (tx, rx) = mpsc::channel();
    center.getDeliveredNotificationsWithCompletionHandler(&RcBlock::new(
        move |items: NonNull<NSArray<UNNotification>>| {
            // SAFETY: the center supplies a non-null array for the duration of this callback.
            let live: HashSet<_> = unsafe { items.as_ref() }
                .iter()
                .map(|n| n.request().content().categoryIdentifier().to_string())
                .collect();
            let _ = tx.send(live);
        },
    ));
    let live = rx.recv_timeout(Duration::from_secs(5))?;
    let (tx, rx) = mpsc::channel();
    center.getNotificationCategoriesWithCompletionHandler(&RcBlock::new(
        move |old: NonNull<NSSet<UNNotificationCategory>>| {
            // SAFETY: the set is valid while the completion handler is running.
            let mut categories: Vec<_> = unsafe { old.as_ref() }
                .iter()
                .filter(|c| {
                    let id = c.identifier().to_string();
                    live.contains(&id) && !new.contains_key(&id)
                })
                .collect();
            categories.extend(new.iter().map(|(id, note)| category(id, note)));
            Center::currentNotificationCenter()
                .setNotificationCategories(&NSSet::from_retained_slice(&categories));
            let _ = tx.send(());
        },
    ));
    rx.recv_timeout(Duration::from_secs(5))?;
    Ok(())
}

fn deliver(batch: Vec<NotificationCommand>) -> Result<()> {
    if batch
        .iter()
        .any(|cmd| matches!(cmd, NotificationCommand::Show(..)))
    {
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |granted: Bool, _: *mut NSError| {
            let _ = tx.send(granted.as_bool());
        });
        Center::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(
            Options::Alert | Options::Sound,
            &done,
        );
        ensure!(
            rx.recv_timeout(Duration::from_secs(45))?,
            "Enable OmniWM Connect in System Settings > Notifications"
        );
    }
    // A category lookup failure must not suppress the notifications themselves.
    let mut result = register_categories(&batch);
    for command in batch {
        let delivered = match command {
            NotificationCommand::Show(note, sound) => show(&note, sound),
            NotificationCommand::Remove(id) => remove(&id),
        };
        result = result.and(delivered);
    }
    result
}

fn main() -> Result<()> {
    autoreleasepool(|_| {
        ensure!(
            NSBundle::mainBundle().bundleIdentifier().is_some(),
            "run the packaged notification helper"
        );
        let (sender, receiver) = mpsc::channel();
        let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        let _delegate = register(sender);
        let worker = std::thread::spawn(move || {
            let result = autoreleasepool(|_| -> Result<()> {
                if std::env::args_os().nth(1).as_deref() == Some("--deliver".as_ref()) {
                    deliver(serde_json::from_reader(std::io::stdin().lock())?)?;
                } else {
                    // A cold launch for a notification response has no stdin.
                    let _ = receiver.recv_timeout(Duration::from_secs(8));
                }
                Ok(())
            });
            dispatch2::DispatchQueue::main().exec_async(|| {
                let app = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
                app.stop(None);
                // stop() takes effect after the next event is processed.
                if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                    NSEventType::ApplicationDefined, NSPoint::default(), NSEventModifierFlags::empty(), 0., 0, None, 0, 0, 0
                ) {
                    app.postEvent_atStart(&event, true);
                }
            });
            result
        });
        app.run();
        worker.join().expect("daemon worker failed")
    })
}

fn show(note: &Notification, sound: bool) -> Result<()> {
    autoreleasepool(|_| {
        let content = UNMutableNotificationContent::new();
        if let Some(id) = category_id(note) {
            content.setCategoryIdentifier(&NSString::from_str(&id));
            let socket = NSString::from_str(&home().join("ipc.sock").to_string_lossy());
            let reply_id = NSString::from_str(note.reply_id.as_deref().unwrap_or_default());
            let info = NSDictionary::from_slices(
                &[ns_string!("socket"), ns_string!("requestReplyId")],
                &[&*socket, &*reply_id],
            );
            // SAFETY: both key and value are immutable property-list strings.
            unsafe { content.setUserInfo(info.cast_unchecked()) };
        }
        content.setTitle(&NSString::from_str(&note.app));
        content.setSubtitle(&NSString::from_str(&note.title));
        content.setBody(&NSString::from_str(&note.text));
        if sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let id = NSString::from_str(&format!("{}/{}", note.device, note.id));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |err: *mut NSError| {
            let _ = tx.send(err.is_null());
        });
        Center::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&done));
        ensure!(
            rx.recv_timeout(Duration::from_secs(5))?,
            "Notification Center delivery failed"
        );
        Ok(())
    })
}

fn remove(identifier: &str) -> Result<()> {
    let ids = NSArray::from_retained_slice(&[NSString::from_str(identifier)]);
    let center = Center::currentNotificationCenter();
    center.removePendingNotificationRequestsWithIdentifiers(&ids);
    center.removeDeliveredNotificationsWithIdentifiers(&ids);
    // Removal has no completion handler. Wait for the next round trip before exiting.
    let (tx, rx) = mpsc::channel();
    center.getDeliveredNotificationsWithCompletionHandler(&RcBlock::new(move |_| {
        let _ = tx.send(());
    }));
    rx.recv_timeout(Duration::from_secs(5))?;
    Ok(())
}
