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
    UNUserNotificationCenter as Center, UNUserNotificationCenterDelegate,
};
use omniwm_connect::{Notification, NotificationCommand, home, ipc_codec, timeout};
use serde_json::{Value, json};
use smol::net::unix::UnixStream;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Sender},
    time::Duration,
};

async fn dismiss(socket: PathBuf, identifier: String) -> Result<()> {
    let mut ipc = Framed::new(UnixStream::connect(socket).await?, ipc_codec());
    ipc.send(json!(["action","hide","dismiss",{"identifier":identifier}]).to_string())
        .await?;
    while let Some(line) = ipc.next().await {
        let reply: Value = serde_json::from_str(&line?)?;
        if reply[0] == "result" && reply[1] == "hide" {
            ensure!(
                reply[2] == true,
                "{}",
                reply[3].as_str().unwrap_or("dismissal failed")
            );
            return Ok(());
        }
    }
    bail!("daemon disconnected")
}

fn category() -> &'static NSString {
    ns_string!("android.clearable")
}
fn dismiss_action() -> &'static NSString {
    ns_string!("android.dismiss")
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
            if &*response.actionIdentifier() == dismiss_action() {
                let request = response.notification().request();
                if &*request.content().categoryIdentifier() == category() {
                    // Launch Services doesn't inherit the sending daemon's environment.
                    let socket = request.content().userInfo().objectForKey(ns_string!("socket"))
                        .and_then(|v| v.downcast::<NSString>().ok())
                        .map(|v| PathBuf::from(v.to_string())).unwrap_or_else(||home().join("ipc.sock"));
                    let action = dismiss(socket, request.identifier().to_string());
                    let result = smol::block_on(timeout(Duration::from_secs(3), action));
                    if !matches!(result, Ok(Ok(()))) {
                        eprintln!("Cannot dismiss Android notification: {result:?}");
                    }
                }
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
    let action = UNNotificationAction::actionWithIdentifier_title_options(
        dismiss_action(),
        ns_string!("Hide"),
        UNNotificationActionOptions::AuthenticationRequired,
    );
    let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        category(),
        &NSArray::from_retained_slice(&[action]),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    );
    center.setNotificationCategories(&NSSet::from_retained_slice(&[category]));
    delegate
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
    let mut result = Ok(());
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
        if note.clearable {
            content.setCategoryIdentifier(category());
            let socket = NSString::from_str(&home().join("ipc.sock").to_string_lossy());
            let info = NSDictionary::from_slices(&[ns_string!("socket")], &[&*socket]);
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
