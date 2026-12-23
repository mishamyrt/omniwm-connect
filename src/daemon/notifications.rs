use anyhow::{Result, ensure};
use omniwm_connect::{NotificationCommand, timeout};
use smol::{Timer, channel::Receiver, io::AsyncWriteExt, process::Command};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

async fn deliver(helper: &Path, batch: &[NotificationCommand]) -> Result<()> {
    // macOS needs the real bundle path to issue sandbox extensions through Homebrew's opt symlink.
    let mut child = Command::new(helper.canonicalize()?)
        .arg("--deliver")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    input.write_all(&serde_json::to_vec(batch)?).await?;
    drop(input);
    ensure!(
        child.status().await?.success(),
        "helper exited unsuccessfully"
    );
    Ok(())
}

pub async fn run(helper: PathBuf, receiver: Receiver<NotificationCommand>) {
    while let Ok(first) = receiver.recv().await {
        // Preserve show/cancel order and share one launch across a burst.
        Timer::after(Duration::from_millis(100)).await;
        let mut batch = vec![first];
        while batch.len() < 128
            && let Ok(next) = receiver.try_recv()
        {
            batch.push(next);
        }
        match timeout(Duration::from_secs(60), deliver(&helper, &batch)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("Cannot deliver macOS notifications: {e}"),
            Err(_) => eprintln!("Notification helper timed out"),
        }
    }
}
