//! Due-date reminders through the platform's notification system.
//!
//! macOS uses UserNotifications and lets the system keep reminders after the
//! app quits. Windows uses WinRT toasts while the process is running: the
//! one-second tick in the window drains a queue rebuilt from the library.
//! Date-only due dates remind at 09:00 local, timestamped ones at their exact
//! time. The desktop app must be running only when the schedule needs to
//! change on macOS; Windows needs it running at delivery time.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{Datelike, Duration, NaiveTime, Timelike};
use flowlist_core::db::Db;
use flowlist_core::model::{AlertEvent, DefaultNotification, Settings, TaskAlert};
use flowlist_core::time::{Stamp, local_to_utc, now};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Unknown,
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
}

impl Permission {
    pub fn label(self) -> &'static str {
        match self {
            Permission::Unknown => "Checking…",
            Permission::NotDetermined => "Not asked yet",
            Permission::Denied => {
                if cfg!(target_os = "windows") {
                    "Turned off in Windows Settings"
                } else {
                    "Denied in System Settings"
                }
            }
            Permission::Authorized => "Allowed",
            Permission::Provisional => "Quietly allowed",
        }
    }

    pub fn allowed(self) -> bool {
        matches!(self, Permission::Authorized | Permission::Provisional)
    }
}

/// The last `UNAuthorizationStatus` we saw. The system reports it through an
/// async callback, so the UI reads this cache and refreshes it when the sheet
/// opens or the user flips the toggle.
static PERMISSION: AtomicU8 = AtomicU8::new(0);
static INSTALLED: OnceLock<()> = OnceLock::new();
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);
static DATA_ROOT: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

const DATE_ONLY_HOUR: u32 = 9;
const HORIZON_DAYS: i64 = 30;

/// The AppUserModelID shared by the Start-menu shortcut, the taskbar and the
/// Windows toast API. It must match the installer's shortcut and registry
/// entry exactly.
pub const WINDOWS_APP_ID: &str = "dev.flowlist.Flowlist";

#[cfg(target_os = "windows")]
static PENDING: Mutex<Vec<Reminder>> = Mutex::new(Vec::new());

pub fn supported() -> bool {
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        bundled()
    }
}

/// The last authorization error, if the system refused the request. Useful in
/// the Settings status line and in probes.
pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|error| error.clone())
}

fn set_last_error(message: impl Into<String>) {
    if let Ok(mut stored) = LAST_ERROR.lock() {
        *stored = Some(message.into());
    }
}

fn clear_last_error() {
    if let Ok(mut stored) = LAST_ERROR.lock() {
        *stored = None;
    }
}

/// Remember which library this process is showing so a toast can carry it
/// back on activation, including when the user chose a custom `--data-dir`.
pub fn remember_root(root: &std::path::Path) {
    if let Ok(mut stored) = DATA_ROOT.lock() {
        *stored = Some(root.to_path_buf());
    }
}

/// macOS refuses notification authorization to ad-hoc signed bundles. The
/// code is ready; a released build needs an Apple Development or Developer ID
/// signature before reminders can be granted.
pub fn signature_blocked() -> bool {
    last_error().is_some_and(|error| error.contains("Notifications are not allowed"))
}

pub fn permission() -> Permission {
    // Screenshot/layout probes can exercise the scheduler without clicking a
    // system prompt. Never set outside tests.
    if std::env::var_os("FLOWLIST_TEST_NOTIFY").is_some() {
        return Permission::Authorized;
    }
    match PERMISSION.load(Ordering::Relaxed) {
        1 => Permission::NotDetermined,
        2 => Permission::Denied,
        3 => Permission::Authorized,
        4 => Permission::Provisional,
        _ => Permission::Unknown,
    }
}

fn store_status(status: isize) {
    let value = match status {
        0 => 1, // not determined
        1 => 2, // denied
        2 => 3, // authorized
        3 => 4, // provisional
        _ => 0,
    };
    PERMISSION.store(value, Ordering::Relaxed);
}

/// Ask the system for the current authorization state. The answer arrives on
/// a callback; call again a moment later to see the result.
pub fn refresh_permission() {
    #[cfg(target_os = "macos")]
    unsafe {
        use block::ConcreteBlock;
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        if !bundled() {
            return;
        }
        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if center.is_null() {
            return;
        }
        let callback = ConcreteBlock::new(|settings: *mut Object| {
            if settings.is_null() {
                return;
            }
            unsafe {
                let status: isize = msg_send![settings, authorizationStatus];
                store_status(status);
            }
        });
        let callback = callback.copy();
        let _: () = msg_send![center, getNotificationSettingsWithCompletionHandler: &*callback];
        // The framework keeps its own copy; the block is tiny and deliberately
        // left alive for the callback.
        let _ = callback;
    }
    #[cfg(target_os = "windows")]
    {
        use windows::UI::Notifications::{NotificationSetting, ToastNotificationManager};
        use windows::core::HSTRING;

        match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(WINDOWS_APP_ID))
            .and_then(|notifier| notifier.Setting())
        {
            Ok(setting) => {
                if setting == NotificationSetting::Enabled {
                    store_status(2);
                    clear_last_error();
                    return;
                }
                store_status(1);
                let message = if setting == NotificationSetting::DisabledForApplication {
                    "Notifications are turned off for Flowlist in Windows Settings."
                } else if setting == NotificationSetting::DisabledForUser {
                    "Notifications are turned off for this account in Windows Settings."
                } else if setting == NotificationSetting::DisabledByGroupPolicy {
                    "Notifications are disabled by group policy."
                } else if setting == NotificationSetting::DisabledByManifest {
                    "Notifications are disabled for this build."
                } else {
                    "Notifications are turned off in Windows Settings."
                };
                set_last_error(message);
            }
            Err(error) => {
                // Windows does not create notification settings for an AUMID
                // until it shows the first toast; Element not found here means
                // "no settings yet", not "notifications are off". Treat it as
                // allowed so the first toast can establish the settings.
                if error.code().0 as u32 == 0x8007_0490 {
                    store_status(2);
                    clear_last_error();
                } else {
                    store_status(1);
                    set_last_error(format!("Could not check notification settings: {error}"));
                }
            }
        }
    }
}

/// Request Alert + Sound permission. The system only shows the prompt once;
/// after that the result is visible through `refresh_permission`.
pub fn request_permission() {
    #[cfg(target_os = "macos")]
    unsafe {
        use block::ConcreteBlock;
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        if !bundled() {
            return;
        }
        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if center.is_null() {
            return;
        }
        let callback = ConcreteBlock::new(|granted: i8, error: *mut Object| {
            let message = unsafe {
                if error.is_null() {
                    None
                } else {
                    let description: *mut Object = msg_send![error, localizedDescription];
                    let text: *const std::os::raw::c_char = if description.is_null() {
                        std::ptr::null()
                    } else {
                        msg_send![description, UTF8String]
                    };
                    Some(if text.is_null() {
                        "notification authorization failed".to_string()
                    } else {
                        std::ffi::CStr::from_ptr(text)
                            .to_string_lossy()
                            .into_owned()
                    })
                }
            };
            if let Ok(mut stored) = LAST_ERROR.lock() {
                *stored = message;
            }
            let _ = granted;
            refresh_permission();
        });
        let callback = callback.copy();
        // UNAuthorizationOptionSound | .alert
        let _: () = msg_send![
            center,
            requestAuthorizationWithOptions: (2usize | 4usize)
            completionHandler: &*callback
        ];
        let _ = callback;
    }
    #[cfg(target_os = "windows")]
    {
        // Windows has no per-app prompt. Enabling the toggle just re-reads
        // whether the system or the user has notifications switched on.
        refresh_permission();
    }
}

/// Set the process AppUserModelID before any window exists on Windows. The
/// taskbar groups the window under the same identity as toasts and the
/// Start-menu shortcut.
#[cfg(target_os = "windows")]
pub fn set_app_id() {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::HSTRING;

    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(WINDOWS_APP_ID));
    }
}

/// Register the process identity and the macOS foreground delegate. The
/// Windows AppUserModelID must match the installer's Start-menu shortcut and
/// registry entry or toasts are silently dropped.
pub fn install() {
    #[cfg(target_os = "macos")]
    {
        if INSTALLED.get().is_some() || !bundled() {
            return;
        }
        if unsafe { install_delegate() } {
            let _ = INSTALLED.set(());
        }
    }
    #[cfg(target_os = "windows")]
    {
        if INSTALLED.set(()).is_err() {
            return;
        }
        set_app_id();
        if let Err(error) = crate::win_shortcut::ensure() {
            set_last_error(format!(
                "Could not register the notification shortcut: {error}"
            ));
        }
    }
}

/// Remove every pending Flowlist reminder.
pub fn clear() {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        if !bundled() {
            return;
        }
        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if !center.is_null() {
            let _: () = msg_send![center, removeAllPendingNotificationRequests];
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(mut pending) = PENDING.lock() {
            pending.clear();
        }
    }
}

/// Rebuild the pending reminders from the current library. Returns how many
/// were scheduled. The pomodoro phase-end alert is always included when its
/// switch is on, even with due-date reminders off: a running timer asked to
/// be told when it finishes.
pub fn schedule(db: &Db, include_due_reminders: bool) -> usize {
    clear();
    #[cfg(target_os = "macos")]
    unsafe {
        if !bundled() || !permission().allowed() {
            return 0;
        }
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if center.is_null() {
            return 0;
        }
        let pending = reminders(db, now(), include_due_reminders);
        let mut scheduled = 0usize;
        for reminder in pending {
            let content: *mut Object = msg_send![class!(UNMutableNotificationContent), new];
            let title = nsstring(&reminder.title);
            let body = nsstring(&reminder.body);
            let sound: *mut Object = msg_send![class!(UNNotificationSound), defaultSound];
            let _: () = msg_send![content, setTitle: title];
            let _: () = msg_send![content, setBody: body];
            let _: () = msg_send![content, setSound: sound];

            let local = reminder.at.with_timezone(&chrono::Local);
            let components: *mut Object = msg_send![class!(NSDateComponents), new];
            let _: () = msg_send![components, setYear: local.year() as isize];
            let _: () = msg_send![components, setMonth: local.month() as isize];
            let _: () = msg_send![components, setDay: local.day() as isize];
            let _: () = msg_send![components, setHour: local.hour() as isize];
            let _: () = msg_send![components, setMinute: local.minute() as isize];
            let trigger: *mut Object = msg_send![
                class!(UNCalendarNotificationTrigger),
                triggerWithDateMatchingComponents: components
                repeats: 0i8
            ];
            let identifier = nsstring(&format!("flowlist.task.{}", reminder.key));
            let request: *mut Object = msg_send![
                class!(UNNotificationRequest),
                requestWithIdentifier: identifier
                content: content
                trigger: trigger
            ];
            if !request.is_null() {
                let _: () = msg_send![
                    center,
                    addNotificationRequest: request
                    withCompletionHandler: std::ptr::null::<Object>()
                ];
                scheduled += 1;
            }
            let _: () = msg_send![content, autorelease];
            let _: () = msg_send![components, autorelease];
        }
        scheduled
    }
    #[cfg(target_os = "windows")]
    {
        // Windows toasts are delivered by this process while it runs. The
        // queue is rebuilt from the library and drained by `tick`.
        let pending = reminders(db, now(), include_due_reminders);
        let count = pending.len();
        if let Ok(mut queue) = PENDING.lock() {
            *queue = pending;
        }
        count
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let _ = db;
        0
    }
}

/// Deliver reminders whose time has passed. Windows has no persistent
/// desktop toast schedule, so the app's one-second tick calls this while it
/// runs; macOS schedules with the system instead and needs no tick.
pub fn tick() {
    #[cfg(target_os = "windows")]
    {
        let due = {
            let Ok(mut pending) = PENDING.lock() else {
                return;
            };
            take_due(&mut pending, now())
        };
        for reminder in due {
            let task = reminder.key.strip_prefix("task.");
            let root = DATA_ROOT.lock().ok().and_then(|slot| slot.clone());
            let payload = root
                .as_ref()
                .map(|root| crate::toast_payload::encode(root, task));
            if let Err(error) = show_toast(&reminder.title, &reminder.body, payload.as_deref()) {
                set_last_error(format!("Could not show a notification: {error}"));
            }
        }
    }
}

/// Remove reminders that are due and return them in order. Kept separate from
/// the queue lock so the rule can be tested on every platform.
#[cfg(any(target_os = "windows", test))]
fn take_due(
    pending: &mut Vec<Reminder>,
    reference: chrono::DateTime<chrono::Utc>,
) -> Vec<Reminder> {
    let mut due = Vec::new();
    pending.retain(|reminder| {
        if reminder.at <= reference {
            due.push(reminder.clone());
            false
        } else {
            true
        }
    });
    due
}

/// A one-off notification for the Settings button.
pub fn send_test() -> bool {
    #[cfg(target_os = "macos")]
    clear();
    #[cfg(target_os = "macos")]
    unsafe {
        if !bundled() || !permission().allowed() {
            return false;
        }
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};

        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if center.is_null() {
            return false;
        }
        let content: *mut Object = msg_send![class!(UNMutableNotificationContent), new];
        let _: () = msg_send![content, setTitle: nsstring("Flowlist test notification")];
        let _: () = msg_send![content, setBody: nsstring("Due reminders are working.")];
        let sound: *mut Object = msg_send![class!(UNNotificationSound), defaultSound];
        let _: () = msg_send![content, setSound: sound];
        let trigger: *mut Object = msg_send![
            class!(UNTimeIntervalNotificationTrigger),
            triggerWithTimeInterval: 3.0
            repeats: 0i8
        ];
        let request: *mut Object = msg_send![
            class!(UNNotificationRequest),
            requestWithIdentifier: nsstring("flowlist.test")
            content: content
            trigger: trigger
        ];
        let _: () = msg_send![
            center,
            addNotificationRequest: request
            withCompletionHandler: std::ptr::null::<Object>()
        ];
        let _: () = msg_send![content, autorelease];
        true
    }
    #[cfg(target_os = "windows")]
    {
        let root = DATA_ROOT.lock().ok().and_then(|slot| slot.clone());
        let payload = root
            .as_ref()
            .map(|root| crate::toast_payload::encode(root, None));
        match show_toast(
            "Flowlist test notification",
            "Due reminders are working.",
            payload.as_deref(),
        ) {
            Ok(()) => {
                clear_last_error();
                true
            }
            Err(error) => {
                set_last_error(format!("Could not show a notification: {error}"));
                false
            }
        }
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        false
    }
}

pub fn open_settings() {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.notifications")
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = super::open_external("ms-settings:notifications");
    }
}

/// Show one toast through the Windows notification platform. The process must
/// carry the same AppUserModelID as an installed Start-menu shortcut.
#[cfg(target_os = "windows")]
fn show_toast(title: &str, body: &str, payload: Option<&str>) -> windows::core::Result<()> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;

    // The launch argument is passed to this executable as one command-line
    // token, so it must not contain spaces. The payload carries the library
    // and task id in hex.
    let launch = payload
        .map(|payload| format!(" launch=\"--toast-payload={}\"", escape_xml(payload)))
        .unwrap_or_default();
    let xml = format!(
        "<toast{launch} activationType=\"foreground\"><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text></binding></visual>\
         <audio src=\"ms-winsoundevent:Notification.Default\"/></toast>",
        escape_xml(title),
        escape_xml(body)
    );
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let notifier =
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(WINDOWS_APP_ID))?;
    notifier.Show(&toast)
}

#[cfg(target_os = "windows")]
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[derive(Clone)]
struct Reminder {
    key: String,
    title: String,
    body: String,
    at: chrono::DateTime<chrono::Utc>,
}

/// The notifications that should be pending right now. A notification is
/// generated from the global default switches, per-item removals, relative
/// alerts and absolute custom times. Pure, so the rules can be tested without
/// macOS.
fn reminders(
    db: &Db,
    reference: chrono::DateTime<chrono::Utc>,
    include_due_reminders: bool,
) -> Vec<Reminder> {
    let settings = &db.settings;
    let mut pending = Vec::new();
    if include_due_reminders {
        push_due_reminders(db, settings, reference, &mut pending);
    }
    push_pomodoro_reminder(db, reference, &mut pending);
    pending.sort_by_key(|reminder| reminder.at);
    pending
}

/// The alert for a running pomodoro phase, at its stored end time. macOS
/// keeps it pending after the app quits (the timer state is in the library,
/// so the next launch or tick reconciles it); Windows drains it from the
/// queue while the app runs. Pausing, skipping or stopping rebuilds the
/// schedule and this entry disappears with the old end time.
fn push_pomodoro_reminder(
    db: &Db,
    reference: chrono::DateTime<chrono::Utc>,
    pending: &mut Vec<Reminder>,
) {
    use flowlist_core::model::{PomodoroPhase, PomodoroStatus};
    let state = &db.pomodoro;
    if !db.settings.pomodoro.notify_on_phase_end || state.status != PomodoroStatus::Running {
        return;
    }
    let Some(ends_at) = state.ends_at else {
        return;
    };
    if ends_at <= reference {
        return;
    }
    let linked = state
        .task_id
        .as_ref()
        .and_then(|id| db.tasks.get(id))
        .map(|task| task.title.clone());
    let (title, tail) = match state.phase {
        PomodoroPhase::Focus => (
            "Pomodoro — focus finished".to_string(),
            "Time for a break".to_string(),
        ),
        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => (
            "Pomodoro — break finished".to_string(),
            "Ready for the next focus".to_string(),
        ),
    };
    let body = match linked {
        Some(title) => format!("{title} · {tail}"),
        None => tail,
    };
    pending.push(Reminder {
        key: "pomodoro.phase".to_string(),
        title,
        body,
        at: ends_at,
    });
}

fn push_due_reminders(
    db: &Db,
    settings: &Settings,
    reference: chrono::DateTime<chrono::Utc>,
    mut pending: &mut Vec<Reminder>,
) {
    for task in db.tasks.values() {
        if task.completed || task.is_trashed() || !db.task_project_is_open(&task.id) {
            continue;
        }
        let location = db
            .effective_project(&task.id)
            .map(|project| db.project_path(&project))
            .unwrap_or_else(|| "Inbox".to_string());
        let tags = item_tags(db, &task.tags);
        push_item_notifications(
            &mut pending,
            settings,
            &format!("task.{}", task.id),
            &task.title,
            &location,
            &tags,
            db.effective_due(&task.id),
            db.effective_defer(&task.id),
            db.effective_planned(&task.id),
            task.estimate_min,
            &task.alerts,
            &task.removed_notifications,
            &task.custom_notifications,
            reference,
        );
    }
    for project in db.projects.values() {
        if project.status.is_closed() || project.is_archived() {
            continue;
        }
        let location = db.project_path(&project.id);
        let tags = item_tags(db, &project.tags);
        push_item_notifications(
            &mut pending,
            settings,
            &format!("project.{}", project.id),
            &project.name,
            &location,
            &tags,
            project.due,
            project.defer,
            project.planned,
            None,
            &project.alerts,
            &project.removed_notifications,
            &project.custom_notifications,
            reference,
        );
    }
}

fn item_tags(db: &Db, tags: &std::collections::BTreeSet<flowlist_core::ids::TagId>) -> Vec<String> {
    tags.iter()
        .filter_map(|tag| db.tags.get(tag).map(|tag| db.tag_path(&tag.id)))
        .take(2)
        .collect()
}

fn push_item_notifications(
    pending: &mut Vec<Reminder>,
    settings: &Settings,
    item_key: &str,
    title: &str,
    location: &str,
    tags: &[String],
    due: Option<Stamp>,
    defer: Option<Stamp>,
    planned: Option<Stamp>,
    estimate: Option<u32>,
    alerts: &[TaskAlert],
    removed: &std::collections::BTreeSet<DefaultNotification>,
    custom: &[Stamp],
    reference: chrono::DateTime<chrono::Utc>,
) {
    let mut push = |at, label: &str, timing: String, key: String| {
        if at <= reference {
            return;
        }
        let mut parts = vec![location.to_string(), label.to_string()];
        if !tags.is_empty() {
            parts.push(tags.join(", "));
        }
        parts.push(timing);
        pending.push(Reminder {
            key: format!("{item_key}.{key}"),
            title: title.to_string(),
            body: parts.join(" · "),
            at,
        });
    };
    for kind in DefaultNotification::ALL {
        if removed.contains(&kind) {
            continue;
        }
        let enabled = match kind {
            DefaultNotification::Defer => settings.default_defer_notification,
            DefaultNotification::Planned => settings.default_planned_notification,
            DefaultNotification::LatestStart => settings.default_latest_start_notification,
            DefaultNotification::Due => settings.default_due_notification,
        };
        if !enabled {
            continue;
        }
        let at = match kind {
            DefaultNotification::Defer => defer.map(reminder_at),
            DefaultNotification::Planned => planned.map(reminder_at),
            DefaultNotification::Due => due.map(reminder_at),
            DefaultNotification::LatestStart => due
                .zip(estimate)
                .map(|(due, estimate)| reminder_at(due) - Duration::minutes(estimate as i64)),
        };
        if let Some(at) = at {
            push(
                at,
                if kind == DefaultNotification::Defer {
                    "Available"
                } else {
                    kind.label()
                },
                "now".to_string(),
                format!("default.{}", kind.slug()),
            );
        }
    }
    for (index, alert) in alerts.iter().enumerate() {
        let base = match alert.event {
            AlertEvent::Due => due,
            AlertEvent::Defer => defer,
            AlertEvent::Planned => planned,
        };
        if let Some(stamp) = base {
            let at = reminder_at(stamp) + Duration::minutes(alert.offset_minutes as i64);
            push(
                at,
                alert.event.label(),
                timing_label(alert.offset_minutes),
                format!("alert.{index}"),
            );
        }
    }
    for (index, stamp) in custom.iter().enumerate() {
        let at = custom_reminder_at(*stamp, settings);
        push(at, "Custom", "now".to_string(), format!("custom.{index}"));
    }
}

pub(super) fn custom_reminder_at(
    stamp: Stamp,
    settings: &Settings,
) -> chrono::DateTime<chrono::Utc> {
    if stamp.has_time {
        stamp.at
    } else {
        let time = settings
            .default_custom_notification_time
            .unwrap_or_else(|| NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN));
        local_to_utc(stamp.local_date(), time)
    }
}

fn timing_label(offset: i32) -> String {
    if offset == 0 {
        return "now".to_string();
    }
    let minutes = offset.unsigned_abs();
    let duration = if minutes % 60 == 0 {
        format!("{}h", minutes / 60)
    } else if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    };
    if offset < 0 {
        format!("in {duration}")
    } else {
        format!("{duration} ago")
    }
}

pub(super) fn reminder_at(due: flowlist_core::time::Stamp) -> chrono::DateTime<chrono::Utc> {
    if due.has_time {
        due.at
    } else {
        let time = NaiveTime::from_hms_opt(DATE_ONLY_HOUR, 0, 0).unwrap_or(NaiveTime::MIN);
        local_to_utc(due.local_date(), time)
    }
}

#[cfg(target_os = "macos")]
fn bundled() -> bool {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let bundle: *mut Object = msg_send![class!(NSBundle), mainBundle];
        if bundle.is_null() {
            return false;
        }
        let identifier: *mut Object = msg_send![bundle, bundleIdentifier];
        !identifier.is_null()
    }
}

#[cfg(not(target_os = "macos"))]
fn bundled() -> bool {
    false
}

#[cfg(target_os = "macos")]
fn nsstring(text: &str) -> *mut objc::runtime::Object {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    let text = std::ffi::CString::new(text).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()] }
}

#[cfg(target_os = "macos")]
unsafe fn install_delegate() -> bool {
    use block::Block;
    use objc::declare::ClassDecl;
    use objc::runtime::{Object, Protocol, Sel};
    use objc::{class, msg_send, sel, sel_impl};

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    extern "C" fn will_present(
        _: &Object,
        _: Sel,
        _: *mut Object,
        _: *mut Object,
        completion: *mut Object,
    ) {
        if completion.is_null() {
            return;
        }
        // UNNotificationPresentationOptionBanner | .sound
        unsafe {
            let block = &*(completion as *const Block<(usize,), ()>);
            let _: () = block.call((16 | 2,));
        }
    }

    extern "C" fn did_receive(
        _: &Object,
        _: Sel,
        _: *mut Object,
        _: *mut Object,
        completion: *mut Object,
    ) {
        if completion.is_null() {
            return;
        }
        unsafe {
            let block = &*(completion as *const Block<(), ()>);
            let _: () = block.call(());
        }
    }

    let Some(protocol) = Protocol::get("UNUserNotificationCenterDelegate") else {
        return false;
    };
    let Some(mut declaration) = ClassDecl::new("FlowlistNotificationDelegate", class!(NSObject))
    else {
        return false;
    };
    declaration.add_protocol(protocol);
    unsafe {
        declaration.add_method(
            sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
            will_present as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
        );
        declaration.add_method(
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            did_receive as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
        );
    }
    declaration.register();

    let delegate: *mut Object = msg_send![class!(FlowlistNotificationDelegate), new];
    if delegate.is_null() {
        return false;
    }
    // The center's delegate is weak; keep our singleton alive for the process.
    let _: () = msg_send![delegate, retain];
    let center: *mut Object =
        msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
    if center.is_null() {
        return false;
    }
    let _: () = msg_send![center, setDelegate: delegate];
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, NaiveTime};
    use flowlist_core::db::Db;
    use flowlist_core::model::{AlertEvent, Project, ProjectStatus, Task, TaskAlert};
    use flowlist_core::time::{Stamp, local_to_utc};

    fn task(title: &str, due: Stamp) -> Task {
        let mut task = Task::new(title);
        task.due = Some(due);
        task
    }

    #[test]
    fn due_reminders_fire_once_and_keep_future_ones() {
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let mut pending = vec![
            Reminder {
                key: "due".into(),
                title: "Due now".into(),
                body: "Inbox".into(),
                at: reference,
            },
            Reminder {
                key: "later".into(),
                title: "Later".into(),
                body: "Inbox".into(),
                at: reference + chrono::Duration::hours(1),
            },
        ];

        let due = take_due(&mut pending, reference);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].key, "due");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].key, "later");

        let later = take_due(&mut pending, reference + chrono::Duration::hours(2));
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].key, "later");
        assert!(pending.is_empty());
    }

    #[test]
    fn reminders_pick_future_due_tasks_and_use_nine_for_date_only() {
        let mut db = Db::new();
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let later = task(
            "Timestamped",
            Stamp::on(
                NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
                NaiveTime::from_hms_opt(10, 30, 0).unwrap(),
            ),
        );
        let date_only = task(
            "Date only",
            Stamp::date_only(NaiveDate::from_ymd_opt(2026, 11, 22).unwrap()),
        );
        let past = task(
            "Past",
            Stamp::on(
                NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
                NaiveTime::from_hms_opt(7, 0, 0).unwrap(),
            ),
        );
        db.add_task_to_inbox(later);
        db.add_task_to_inbox(date_only);
        db.add_task_to_inbox(past);

        let pending = reminders(&db, reference, true);
        assert_eq!(pending.len(), 2);
        let date_only_reminder = pending
            .iter()
            .find(|reminder| reminder.title == "Date only")
            .unwrap();
        assert_eq!(
            date_only_reminder.at.with_timezone(&chrono::Local).hour(),
            9
        );
    }

    #[test]
    fn custom_alerts_schedule_alongside_default_notifications() {
        let mut db = Db::new();
        db.settings.default_due_notification = true;
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let mut custom = task(
            "Custom alerts",
            Stamp::on(
                NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
                NaiveTime::from_hms_opt(10, 30, 0).unwrap(),
            ),
        );
        custom.defer = Some(Stamp::on(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        ));
        custom.alerts = vec![
            TaskAlert::new(AlertEvent::Due, -30),
            TaskAlert::new(AlertEvent::Defer, 0),
        ];
        db.add_task_to_inbox(custom);

        let pending = reminders(&db, reference, true);
        assert_eq!(pending.len(), 3);
        assert!(
            pending
                .iter()
                .any(|reminder| reminder.body.contains("Due · in 30m"))
        );
        assert!(
            pending
                .iter()
                .any(|reminder| reminder.body.contains("Available · now"))
        );
        assert!(
            pending
                .iter()
                .any(|reminder| reminder.body.contains("Due · now"))
        );

        // Removing the default due notification leaves the relative alerts.
        db.tasks
            .values_mut()
            .next()
            .unwrap()
            .removed_notifications
            .insert(DefaultNotification::Due);
        let remaining = reminders(&db, reference, true);
        assert_eq!(remaining.len(), 2);
        assert!(
            remaining
                .iter()
                .all(|reminder| !reminder.key.contains("default.due"))
        );
    }

    #[test]
    fn default_notifications_cover_defer_planned_latest_start_and_due() {
        let mut db = Db::new();
        db.settings.default_defer_notification = true;
        db.settings.default_planned_notification = true;
        db.settings.default_latest_start_notification = true;
        db.settings.default_due_notification = true;
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let mut item = task(
            "All defaults",
            Stamp::on(
                NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
                NaiveTime::from_hms_opt(10, 30, 0).unwrap(),
            ),
        );
        item.defer = Some(Stamp::on(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        ));
        item.planned = Some(Stamp::on(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(9, 30, 0).unwrap(),
        ));
        item.estimate_min = Some(30);
        db.add_task_to_inbox(item);

        let pending = reminders(&db, reference, true);
        assert_eq!(pending.len(), 4);
        assert!(pending.iter().any(|r| r.body.contains("Latest start")));
        assert!(pending.iter().any(|r| r.body.contains("Available")));
        assert!(pending.iter().any(|r| r.body.contains("Planned")));
        assert!(pending.iter().any(|r| r.body.contains("Due")));

        let task_id = db.tasks.keys().next().unwrap().clone();
        let task = db.tasks.get_mut(&task_id).unwrap();
        task.removed_notifications
            .insert(flowlist_core::model::DefaultNotification::Due);
        assert!(
            !reminders(&db, reference, true)
                .iter()
                .any(|r| r.body.contains("Due"))
        );
    }

    #[test]
    fn project_and_custom_notifications_are_scheduled() {
        let mut db = Db::new();
        db.settings.default_due_notification = true;
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let mut project = Project::new("Notify project");
        project.due = Some(Stamp::on(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(12, 0, 0).unwrap(),
        ));
        project.custom_notifications.push(Stamp::date_only(
            NaiveDate::from_ymd_opt(2026, 11, 22).unwrap(),
        ));
        db.add_project(project);

        let pending = reminders(&db, reference, true);
        assert!(
            pending
                .iter()
                .any(|r| r.title == "Notify project" && r.body.contains("Due"))
        );
        let custom = pending.iter().find(|r| r.body.contains("Custom")).unwrap();
        assert_eq!(custom.at.with_timezone(&chrono::Local).hour(), 9);
    }

    #[test]
    fn reminders_skip_completed_trashed_and_closed_projects() {
        let mut db = Db::new();
        let reference = local_to_utc(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
        );
        let due = Stamp::on(
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
            NaiveTime::from_hms_opt(12, 0, 0).unwrap(),
        );
        let mut completed = task("Completed", due);
        completed.completed = true;
        db.add_task_to_inbox(completed);
        let mut trashed = task("Trashed", due);
        trashed.trashed_at = Some(reference);
        db.add_task_to_inbox(trashed);

        let mut project = Project::new("Closed");
        project.status = ProjectStatus::Done;
        let project_id = db.add_project(project);
        let mut in_project = task("In closed project", due);
        in_project.project = Some(project_id);
        db.tasks.insert(in_project.id.clone(), in_project);

        let mut archived = Project::new("Archived");
        archived.archived = Some(true);
        archived.due = Some(due);
        let archived_id = db.add_project(archived);
        let mut in_archived = task("In archived project", due);
        in_archived.project = Some(archived_id);
        db.tasks.insert(in_archived.id.clone(), in_archived);

        assert!(reminders(&db, reference, true).is_empty());
    }

    #[test]
    fn pomodoro_phase_end_is_reminded_even_with_due_reminders_off() {
        use flowlist_core::model::{PomodoroConfig, PomodoroState, PomodoroStatus};
        let reference = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let mut db = Db::new();
        let config = PomodoroConfig::default();
        let mut state = PomodoroState::armed(&config);
        state.start(&config, reference, None);
        assert_eq!(state.status, PomodoroStatus::Running);
        db.pomodoro = state;

        let with_due = reminders(&db, reference, true);
        let pomo: Vec<_> = with_due
            .iter()
            .filter(|r| r.key == "pomodoro.phase")
            .collect();
        assert_eq!(pomo.len(), 1);
        assert!(pomo[0].title.contains("focus finished"));
        assert_eq!(pomo[0].at, reference + chrono::Duration::minutes(25));

        // Due reminders off: the phase-end alert stays.
        let without_due = reminders(&db, reference, false);
        assert!(without_due.iter().any(|r| r.key == "pomodoro.phase"));

        // Pausing or switching the alert off removes it.
        db.pomodoro.pause(reference);
        assert!(reminders(&db, reference, false).is_empty());
        db.pomodoro.start(&config, reference, None);
        db.settings.pomodoro.notify_on_phase_end = false;
        assert!(reminders(&db, reference, false).is_empty());
    }
}
