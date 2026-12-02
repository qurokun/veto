use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{ErrorKind, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::DateTime,
    UI::Notifications::{ScheduledToastNotification, ToastNotification, ToastNotificationManager},
    core::{GUID, HRESULT, HSTRING, h},
};
use windows_sys::{
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
    },
    core::w,
};

const APP_ID: &HSTRING = h!("qurokun.Veto");
const STOP_URI: &str = "qurokun-veto://stop/";
const ACTION_FILE: &str = "timer-action";
const TIMER_TITLE: &str = "Timer finished";
const TIMER_BODY: &str = "Sites stay blocked until you stop blocking.";
const ICON: &[u8] = include_bytes!("../../assets/veto.png");

fn timer_content(token: &str) -> String {
    format!(
        r#"<toast scenario="reminder"><visual><binding template="ToastGeneric"><text>{TIMER_TITLE}</text><text>{TIMER_BODY}</text></binding></visual><actions><action content="Stop blocking" activationType="protocol" arguments="{STOP_URI}{token}"/><action content="Dismiss" activationType="system" arguments="dismiss"/></actions></toast>"#
    )
}

pub(super) fn forget_action(dir: &Path) -> Result<()> {
    match fs::remove_file(dir.join(ACTION_FILE)) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

pub(super) fn matches_action(dir: &Path, uri: &str) -> Result<bool> {
    let Some(token) = uri.strip_prefix(STOP_URI) else {
        return Ok(false);
    };
    if token.len() != 32 || !token.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Ok(false);
    }
    match fs::read(dir.join(ACTION_FILE)) {
        Ok(saved) => Ok(saved == token.as_bytes()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn schedule(dir: &Path, seconds_left: u64) -> Result<()> {
    let deadline = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + seconds_left;
    let mut command = OsString::from("\"");
    command.push(std::env::current_exe()?);
    command.push("\" __timer_action \"%1\"");
    set_text(
        w!("Software\\Classes\\qurokun-veto\\shell\\open\\command"),
        std::ptr::null(),
        &command,
    )?;
    set_text(
        w!("Software\\Classes\\qurokun-veto"),
        w!("URL Protocol"),
        OsStr::new(""),
    )?;
    let token = format!("{:032x}", GUID::new()?.to_u128());
    let mut saved = tempfile::NamedTempFile::new_in(dir)?;
    saved.write_all(token.as_bytes())?;
    saved.persist(dir.join(ACTION_FILE))?;
    schedule_at(deadline, h!("time-lock"), &timer_content(&token))
}

fn set_text(key: *const u16, name: *const u16, value: &OsStr) -> Result<()> {
    let data: Vec<_> = value.encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_SZ,
            data.as_ptr().cast(),
            size_of_val(data.as_slice()) as u32,
        )
    };
    ensure!(
        result == 0,
        "Could not register Veto notifications: {}",
        std::io::Error::from_raw_os_error(result as i32)
    );
    Ok(())
}

fn register_sender() -> Result<()> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Find local app data")?)
        .join("veto");
    let icon_path = dir.join("notification-icon.png");
    match fs::read(&icon_path) {
        Ok(bytes) if bytes == ICON => {}
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
        _ => {
            fs::create_dir_all(&dir)?;
            let mut icon = tempfile::NamedTempFile::new_in(dir)?;
            icon.write_all(ICON)?;
            icon.persist(&icon_path)?;
        }
    }
    let key = w!("Software\\Classes\\AppUserModelId\\qurokun.Veto");
    set_text(key, w!("IconUri"), icon_path.as_os_str())?;
    set_text(key, w!("DisplayName"), OsStr::new("Veto"))
}

fn schedule_at(unix_seconds: u64, id: &HSTRING, message: &str) -> Result<()> {
    register_sender().context("Register the Veto notification icon")?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(APP_ID)
        .context("Create notification sender")?;
    // Windows creates the notification channel for an unpackaged app on its first Show.
    if notifier
        .Setting()
        .is_err_and(|e| e.code() == HRESULT::from_win32(ERROR_NOT_FOUND))
    {
        let xml = XmlDocument::new()?;
        xml.LoadXml(h!(r#"<toast><visual><binding template="ToastGeneric"><text>Veto</text></binding></visual><audio silent="true"/></toast>"#))?;
        let registration = ToastNotification::CreateToastNotification(&xml)?;
        registration.SetSuppressPopup(true)?;
        registration.SetTag(h!("register"))?;
        registration.SetGroup(h!("setup"))?;
        notifier
            .Show(&registration)
            .context("Register Veto with Windows notifications")?;
        ToastNotificationManager::History()?.RemoveGroupWithId(h!("setup"), APP_ID)?;
    }
    // WinRT uses 100-nanosecond ticks since 1601. The service counts whole Unix seconds.
    let deadline = DateTime {
        UniversalTime: (unix_seconds as i64 + 11_644_473_600) * 10_000_000,
    };
    let xml = XmlDocument::new().context("Create toast XML")?;
    xml.LoadXml(&message.into())?;
    let mut obsolete = Vec::new();
    for previous in notifier
        .GetScheduledToastNotifications()
        .context("Read scheduled notifications")?
    {
        if previous.Id()? == *id {
            if previous.DeliveryTime()? == deadline
                && previous.Content()?.GetXml()? == xml.GetXml()?
            {
                return Ok(());
            }
            obsolete.push(previous);
        }
    }
    for previous in obsolete {
        notifier.RemoveFromSchedule(&previous)?;
    }
    let toast = ScheduledToastNotification::CreateScheduledToastNotification(&xml, deadline)?;
    toast.SetId(id)?;
    toast.SetTag(id)?;
    toast.SetGroup(h!("timers"))?;
    notifier
        .AddToSchedule(&toast)
        .context("Schedule the Windows notification")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_current_timer_can_authorize_stop() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let token = "0123456789abcdef0123456789abcdef";
        let uri = format!("{STOP_URI}{token}");
        assert!(!matches_action(dir.path(), &uri)?);
        fs::write(dir.path().join(ACTION_FILE), token)?;
        assert!(matches_action(dir.path(), &uri)?);
        for invalid in [
            format!("{uri}?extra"),
            format!("{uri}/"),
            format!("qurokun-veto://close/{token}"),
        ] {
            assert!(!matches_action(dir.path(), &invalid)?);
        }
        fs::write(
            dir.path().join(ACTION_FILE),
            "00000000000000000000000000000001",
        )?;
        assert!(!matches_action(dir.path(), &uri)?);
        forget_action(dir.path())?;
        assert!(!matches_action(
            dir.path(),
            &format!("{STOP_URI}00000000000000000000000000000001")
        )?);
        Ok(())
    }

    #[test]
    #[ignore = "schedules a test notification on the signed-in Windows desktop"]
    fn schedules_and_replaces_one_timer_notification() -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let id = h!("time-lock-test");
        let token = format!("{:032x}", GUID::new()?.to_u128());
        let message = timer_content(&token).replace(TIMER_TITLE, &format!("[Test] {TIMER_TITLE}"));
        schedule_at(now + 120, id, &message)?;
        schedule_at(now + 12, id, &message)?;
        schedule_at(now + 12, id, &message)?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(APP_ID)
            .context("Create notification sender")?;
        let matching: Vec<_> = notifier
            .GetScheduledToastNotifications()?
            .into_iter()
            .filter(|item| item.Id().as_ref() == Ok(id))
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(
            matching[0].DeliveryTime()?.UniversalTime,
            (now as i64 + 12 + 11_644_473_600) * 10_000_000
        );
        let history = ToastNotificationManager::History()?;
        let timeout = std::time::Instant::now() + std::time::Duration::from_secs(65);
        loop {
            for item in history.GetHistoryWithId(APP_ID)? {
                if item.Tag()? == *id && item.Content()?.GetXml()?.to_string().contains(&token) {
                    let xml = item.Content()?;
                    assert_eq!(
                        xml.SelectSingleNode(h!("/toast/visual/binding/text[2]"))?
                            .InnerText()?
                            .to_string(),
                        TIMER_BODY
                    );
                    xml.SelectSingleNode(&format!("/toast/actions/action[@activationType='protocol' and @content='Stop blocking' and @arguments='{STOP_URI}{token}']").into())?;
                    xml.SelectSingleNode(h!("/toast/actions/action[@activationType='system' and @content='Dismiss' and @arguments='dismiss']"))?;
                    history
                        .RemoveGroupedTagWithId(id, h!("timers"), APP_ID)
                        .context("Dismiss the delivered test notification")?;
                    return Ok(());
                }
            }
            ensure!(
                std::time::Instant::now() < timeout,
                "Test toast was not delivered; notification setting: {:?}",
                notifier.Setting()?
            );
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
}
