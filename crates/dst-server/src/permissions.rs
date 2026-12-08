use anyhow::Result;

use crate::{
    files::{RoomLock, RoomReader, StoppedRoom, edit_permission, permission_users},
    model::Request,
    room::{Permissions, RoomReply},
};

pub(crate) enum OfflinePermission<'a> {
    Read(PermissionQuery<'a>),
    Edit(PermissionEdit<'a>),
}

pub(crate) enum PermissionQuery<'a> {
    All,
    Blocklist,
    Contains(&'static str, &'a str),
}

pub(crate) struct PermissionEdit<'a> {
    file: &'static str,
    userid: &'a str,
    remove: bool,
}

impl<'a> OfflinePermission<'a> {
    pub(crate) fn from_request(request: &'a Request) -> Option<Self> {
        use PermissionQuery::{All, Blocklist, Contains};
        let edit = |file, userid, remove| {
            Self::Edit(PermissionEdit {
                file,
                userid,
                remove,
            })
        };
        Some(match request {
            Request::ReadPermissions {} => Self::Read(All),
            Request::Blocklist {} => Self::Read(Blocklist),
            Request::IsBlocked { userid } => Self::Read(Contains("blocklist.txt", userid)),
            Request::IsAdmin { userid } => Self::Read(Contains("adminlist.txt", userid)),
            Request::IsWhitelisted { userid } => Self::Read(Contains("whitelist.txt", userid)),
            Request::Ban {
                userid,
                seconds: None,
            } => edit("blocklist.txt", userid, false),
            Request::Unban { userid } => edit("blocklist.txt", userid, true),
            Request::SetAdmin { userid, enabled } => edit("adminlist.txt", userid, !enabled),
            Request::Whitelist { userid } => edit("whitelist.txt", userid, false),
            Request::Unwhitelist { userid } => edit("whitelist.txt", userid, true),
            _ => return None,
        })
    }
}

impl PermissionQuery<'_> {
    pub(crate) fn read(self, room: &RoomReader) -> Result<RoomReply> {
        match self {
            Self::All => read(room).map(RoomReply::Permissions),
            Self::Blocklist => {
                let mut users = users(room, "blocklist.txt")?;
                users.sort();
                users.dedup();
                Ok(RoomReply::Users(users))
            }
            Self::Contains(file, userid) => contains(room, file, userid).map(RoomReply::Bool),
        }
    }
}

fn users(room: &RoomReader, file: &str) -> Result<Vec<String>> {
    Ok(permission_users(
        &room.read_optional_bytes(file)?.unwrap_or_default(),
    ))
}

pub(crate) fn read(room: &RoomReader) -> Result<Permissions> {
    Ok(Permissions {
        adminlist: users(room, "adminlist.txt")?,
        whitelist: users(room, "whitelist.txt")?,
        blocklist: users(room, "blocklist.txt")?,
    })
}

pub(crate) fn contains(room: &RoomReader, file: &str, userid: &str) -> Result<bool> {
    Ok(users(room, file)?.iter().any(|entry| entry == userid))
}

pub(crate) fn set_admin(lock: &mut RoomLock, userid: &str, enabled: bool) -> Result<Vec<String>> {
    let source = lock
        .read_optional_bytes("adminlist.txt")?
        .unwrap_or_default();
    let updated = edit_permission(&source, userid, !enabled);
    if updated != source {
        lock.replace_adminlist(&updated)?;
    }
    Ok(permission_users(&updated))
}

impl PermissionEdit<'_> {
    pub(crate) fn apply(self, stopped: &mut StoppedRoom<'_>) -> Result<RoomReply> {
        let source = stopped.read_optional_bytes(self.file)?.unwrap_or_default();
        let updated = edit_permission(&source, self.userid, self.remove);
        if updated != source {
            stopped.replace_permission(self.file, &updated)?;
        }
        Ok(RoomReply::Done)
    }
}
