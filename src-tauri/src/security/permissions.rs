//! Permission catalogue and built-in roles.

use serde::Serialize;

macro_rules! permissions {
    ($( $konst:ident = $name:literal, $desc:literal; )*) => {
        $( pub const $konst: &str = $name; )*

        #[derive(Debug, Clone, Serialize)]
        pub struct PermissionInfo {
            pub name: &'static str,
            pub description: &'static str,
        }

        pub const ALL: &[PermissionInfo] = &[
            $( PermissionInfo { name: $name, description: $desc }, )*
        ];
    };
}

permissions! {
    LIVE_VIEW        = "live.view",        "View live video";
    PLAYBACK_VIEW    = "playback.view",    "Search and play back recordings";
    EXPORT_VIDEO     = "export.video",     "Export video and snapshots";
    PTZ_CONTROL      = "ptz.control",      "Operate PTZ cameras";
    DEVICES_VIEW     = "devices.view",     "View the device inventory";
    DEVICES_MANAGE   = "devices.manage",   "Add, edit and delete devices and groups";
    DISCOVERY_RUN    = "discovery.run",    "Run device discovery on authorised networks";
    EVENTS_VIEW      = "events.view",      "View events and alarms";
    EVENTS_ACK       = "events.acknowledge", "Acknowledge events";
    RECORDING_MANAGE = "recording.manage", "Start, stop and schedule local recording";
    STORAGE_MANAGE   = "storage.manage",   "Configure storage locations and retention";
    LAYOUTS_SHARED   = "layouts.shared",   "Create and edit shared layouts";
    USERS_MANAGE     = "users.manage",     "Manage users, roles and permissions";
    SETTINGS_MANAGE  = "settings.manage",  "Change application and network settings";
    AUDIT_VIEW       = "audit.view",       "View the audit log";
    BACKUP_MANAGE    = "backup.manage",    "Back up and restore the database";
    CHANNELS_ALL     = "channels.all",     "Access every camera channel regardless of scoped grants";
}

pub fn is_known(name: &str) -> bool {
    ALL.iter().any(|p| p.name == name)
}

pub struct BuiltinRole {
    pub name: &'static str,
    pub description: &'static str,
    pub permissions: &'static [&'static str],
}

pub const ROLE_ADMIN: &str = "Administrator";

/// Built-in roles are created on first start. The Administrator role always
/// holds every permission and cannot be edited or deleted.
pub const BUILTIN_ROLES: &[BuiltinRole] = &[
    BuiltinRole { name: ROLE_ADMIN, description: "Full access to every function", permissions: &[] },
    BuiltinRole {
        name: "Operator",
        description: "Live monitoring, playback, PTZ, event handling and export",
        permissions: &[
            LIVE_VIEW,
            PLAYBACK_VIEW,
            EXPORT_VIDEO,
            PTZ_CONTROL,
            DEVICES_VIEW,
            EVENTS_VIEW,
            EVENTS_ACK,
            CHANNELS_ALL,
        ],
    },
    BuiltinRole {
        name: "Viewer",
        description: "Live monitoring of assigned cameras only",
        permissions: &[LIVE_VIEW, EVENTS_VIEW],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_roles_only_reference_known_permissions() {
        for role in BUILTIN_ROLES {
            for p in role.permissions {
                assert!(is_known(p), "{p} is not in the catalogue");
            }
        }
    }

    #[test]
    fn permission_names_are_unique() {
        let mut names: Vec<_> = ALL.iter().map(|p| p.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }
}
