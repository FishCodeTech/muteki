//! Workspace consent and UserNotifications receipts for the native desktop.
use crate::{bridge::Context, policy::BridgeError};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub connection_version: u64,
    pub service_id: String,
    pub identity_id: String,
    pub origin: String,
}

impl Scope {
    pub fn key(&self) -> String {
        json!([self.origin, self.service_id, self.identity_id]).to_string()
    }

    pub fn matches_active(&self, active: &Scope) -> bool {
        !self.origin.is_empty()
            && !self.service_id.is_empty()
            && !self.identity_id.is_empty()
            && self.origin == active.origin
            && self.service_id == active.service_id
            && self.identity_id == active.identity_id
    }
}

/// Whether a notification for `thread_id` should be suppressed because that
/// thread is currently visible in the active workbench window (whether focus is
/// in the main webview or the preview webview).
#[cfg(test)]
pub fn should_suppress_foreground(
    test: bool,
    document_visible: bool,
    window_active: bool,
    visible_threads: &[String],
    thread_id: &str,
) -> bool {
    !test
        && document_visible
        && window_active
        && !thread_id.is_empty()
        && visible_threads.iter().any(|t| t == thread_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundDelivery {
    None,
    SystemNotification,
    AppCue,
}

pub fn resolve_sound_delivery(want_sound: bool, system: &Value) -> SoundDelivery {
    if !want_sound {
        return SoundDelivery::None;
    }
    let granted = system["systemPermission"].as_str() == Some("granted");
    let sound_enabled = system["systemNotificationSettings"]["soundSettingRaw"].as_i64() == Some(2);
    if granted && sound_enabled {
        SoundDelivery::SystemNotification
    } else {
        SoundDelivery::AppCue
    }
}

pub struct WindowVisibility<'a> {
    pub window_id: &'a str,
    pub visible: bool,
    pub focused: bool,
    pub scope: Scope,
    pub route: &'a str,
    pub visible_threads: &'a [String],
}

pub fn active_visible_threads_for_scope(
    target: &Scope,
    focus_initialized: bool,
    key_window_id: Option<&str>,
    windows: &[WindowVisibility<'_>],
) -> Vec<String> {
    let mut out = Vec::new();
    for window in windows {
        let window_focused = if focus_initialized {
            key_window_id == Some(window.window_id)
        } else {
            window.focused
        };
        if !window.visible || !window_focused || !target.matches_active(&window.scope) {
            continue;
        }
        for tid in crate::policy::collect_visible_threads(window.route, window.visible_threads) {
            if !out.contains(&tid) {
                out.push(tid);
            }
        }
    }
    out
}

/// Per-scope sound and delivery deduplication store.
#[derive(Default, Debug, Clone)]
pub struct ScopedDedupeStore {
    sounds_by_scope: HashMap<String, HashSet<String>>,
    delivered_by_scope: HashMap<String, HashMap<String, Value>>,
}

impl ScopedDedupeStore {
    pub fn has_sound(&self, scope: &Scope, dedupe_key: &str) -> bool {
        self.sounds_by_scope
            .get(&scope.key())
            .is_some_and(|set| set.contains(dedupe_key))
    }

    pub fn record_sound(&mut self, scope: &Scope, dedupe_key: &str) {
        if self.sounds_by_scope.len() > 256 && !self.sounds_by_scope.contains_key(&scope.key()) {
            self.sounds_by_scope.clear();
        }
        let set = self.sounds_by_scope.entry(scope.key()).or_default();
        if set.len() >= 1024 {
            set.clear();
        }
        set.insert(dedupe_key.to_owned());
    }

    pub fn get_delivered(&self, scope: &Scope, dedupe_key: &str) -> Option<Value> {
        self.delivered_by_scope
            .get(&scope.key())
            .and_then(|map| map.get(dedupe_key))
            .cloned()
    }

    pub fn record_delivered(&mut self, scope: &Scope, dedupe_key: &str, receipt: Value) {
        if self.delivered_by_scope.len() > 256 && !self.delivered_by_scope.contains_key(&scope.key()) {
            self.delivered_by_scope.clear();
        }
        let map = self.delivered_by_scope.entry(scope.key()).or_default();
        if map.len() >= 1024 {
            map.clear();
        }
        map.insert(dedupe_key.to_owned(), receipt);
    }

    #[cfg(test)]
    pub fn clear_scope(&mut self, scope_key: &str) {
        self.sounds_by_scope.remove(scope_key);
        self.delivered_by_scope.remove(scope_key);
    }
}

fn consent_path(context: &Context) -> PathBuf {
    context.state.join("desktop/notification-consents.json")
}

pub fn choice(context: &Context, scope: &Scope) -> Result<Option<bool>, BridgeError> {
    let bytes = match fs::read(consent_path(context)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(BridgeError::new("desktop.notification_preferences_failed", error.to_string())),
    };
    let choices: BTreeMap<String, bool> = serde_json::from_slice(&bytes)
        .map_err(|error| BridgeError::new("desktop.notification_preferences_failed", error.to_string()))?;
    Ok(choices.get(&scope.key()).copied())
}

pub fn save_choice(context: &Context, scope: &Scope, allow: bool) -> Result<(), BridgeError> {
    let file = consent_path(context);
    let mut choices: BTreeMap<String, bool> = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| BridgeError::new("desktop.notification_preferences_failed", error.to_string()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(BridgeError::new("desktop.notification_preferences_failed", error.to_string())),
    };
    choices.insert(scope.key(), allow);
    let directory = file.parent().expect("notification consents have a directory");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)
        .map_err(|error| BridgeError::new("desktop.notification_preferences_failed", error.to_string()))?;
    let temporary = directory.join(format!(".notification-consents-{}.tmp", uuid::Uuid::new_v4()));
    let mut writer = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)
        .map_err(|error| BridgeError::new("desktop.notification_preferences_failed", error.to_string()))?;
    let result = writer.write_all(serde_json::to_string_pretty(&choices).expect("boolean choices serialize").as_bytes())
        .and_then(|()| writer.sync_all())
        .and_then(|()| fs::rename(&temporary, &file));
    if result.is_err() { let _ = fs::remove_file(&temporary); }
    result.map_err(|error| BridgeError::new("desktop.notification_preferences_failed", error.to_string()))
}

pub fn status(scope: &Scope, choice: Option<bool>, system: Result<Value, BridgeError>, delivery: Option<&Value>) -> Value {
    let workspace_permission = match choice { Some(true) => "granted", Some(false) => "denied", None => "default" };
    let mut value = json!({
        "connectionVersion":scope.connection_version,"serviceId":scope.service_id,"identityId":scope.identity_id,
        "permission":workspace_permission,"workspacePermission":workspace_permission,"host":"desktop-client",
        "code":match choice { Some(true) => "desktop.notifications_workspace_allowed", Some(false) => "desktop.notifications_workspace_denied", None => "desktop.notifications_not_requested" },
    });
    match system {
        Ok(settings) => {
            value["systemPermission"] = json!(match settings["authorizationStatus"].as_str().unwrap_or("") {
                "notDetermined" => "default", "denied" => "denied", "authorized" => "granted", "provisional" => "provisional", "ephemeral" => "ephemeral", _ => "unknown",
            });
            value["systemNotificationSettings"] = settings;
        }
        Err(error) => {
            value["systemPermission"] = json!("unknown");
            value["systemPermissionError"] = error.to_json();
        }
    }
    if let Some(delivery) = delivery { value["delivery"] = delivery.clone(); }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scope(service: &str, identity: &str, version: u64) -> Scope {
        Scope {
            connection_version: version,
            service_id: service.into(),
            identity_id: identity.into(),
            origin: "http://127.0.0.1:8100".into(),
        }
    }

    #[test]
    fn scope_matching_and_per_scope_dedupe_isolation() {
        let s1 = sample_scope("svc-1", "id-1", 1);
        let s1_v2 = sample_scope("svc-1", "id-1", 2);
        let s2 = sample_scope("svc-2", "id-1", 2);

        assert!(s1.matches_active(&s1_v2));
        assert!(!s1.matches_active(&s2));

        let mut store = ScopedDedupeStore::default();
        store.record_sound(&s1, "dedupe-1");
        store.record_delivered(&s1, "dedupe-1", json!({"status": "shown"}));

        assert!(store.has_sound(&s1, "dedupe-1"));
        assert!(!store.has_sound(&s2, "dedupe-1"));
        assert!(store.get_delivered(&s1, "dedupe-1").is_some());
        assert!(store.get_delivered(&s2, "dedupe-1").is_none());

        store.clear_scope(&s1.key());
        assert!(!store.has_sound(&s1, "dedupe-1"));
        assert!(store.get_delivered(&s1, "dedupe-1").is_none());
    }

    #[test]
    fn foreground_suppression_covers_chat_and_src_visible_threads() {
        let visible = vec!["chat-1".to_owned(), "src-2".to_owned()];
        assert!(should_suppress_foreground(false, true, true, &visible, "chat-1"));
        assert!(should_suppress_foreground(false, true, true, &visible, "src-2"));
        assert!(!should_suppress_foreground(false, true, true, &visible, "background-3"));
        assert!(!should_suppress_foreground(true, true, true, &visible, "chat-1"));
        assert!(!should_suppress_foreground(false, true, false, &visible, "chat-1"));
    }

    #[test]
    fn sound_delivery_prefers_system_only_when_granted_and_sound_enabled() {
        let granted_sound_on = json!({
            "systemPermission": "granted",
            "systemNotificationSettings": { "soundSettingRaw": 2 }
        });
        let granted_sound_off = json!({
            "systemPermission": "granted",
            "systemNotificationSettings": { "soundSettingRaw": 1 }
        });
        let provisional_sound_on = json!({
            "systemPermission": "provisional",
            "systemNotificationSettings": { "soundSettingRaw": 2 }
        });
        let unknown_status = json!({ "systemPermission": "unknown" });

        assert_eq!(resolve_sound_delivery(false, &granted_sound_on), SoundDelivery::None);
        assert_eq!(resolve_sound_delivery(true, &granted_sound_on), SoundDelivery::SystemNotification);
        assert_eq!(resolve_sound_delivery(true, &granted_sound_off), SoundDelivery::AppCue);
        assert_eq!(resolve_sound_delivery(true, &provisional_sound_on), SoundDelivery::AppCue);
        assert_eq!(resolve_sound_delivery(true, &unknown_status), SoundDelivery::AppCue);
    }

    #[test]
    fn active_visible_threads_respects_focus_and_scope() {
        let s1 = sample_scope("svc-1", "id-1", 1);
        let s2 = sample_scope("svc-2", "id-1", 1);
        let main_threads = vec!["t-explicit".to_owned()];
        let other_threads = vec!["t-other".to_owned()];
        let windows = vec![
            WindowVisibility {
                window_id: "main",
                visible: true,
                focused: true,
                scope: s1.clone(),
                route: "/chat/t-main",
                visible_threads: &main_threads,
            },
            WindowVisibility {
                window_id: "window-2",
                visible: true,
                focused: false,
                scope: s1.clone(),
                route: "/chat/t-secondary",
                visible_threads: &[],
            },
            WindowVisibility {
                window_id: "window-3",
                visible: true,
                focused: true,
                scope: s2.clone(),
                route: "/chat/t-other-scope",
                visible_threads: &other_threads,
            },
        ];

        assert_eq!(
            active_visible_threads_for_scope(&s1, true, Some("main"), &windows),
            vec!["t-main".to_owned(), "t-explicit".to_owned()]
        );
        assert!(active_visible_threads_for_scope(&s1, true, None, &windows).is_empty());
        assert_eq!(
            active_visible_threads_for_scope(&s1, true, Some("window-2"), &windows),
            vec!["t-secondary".to_owned()]
        );
        assert!(active_visible_threads_for_scope(&s1, true, Some("window-3"), &windows).is_empty());
        assert_eq!(
            active_visible_threads_for_scope(&s2, false, None, &windows),
            vec!["t-other-scope".to_owned(), "t-other".to_owned()]
        );
    }
}
