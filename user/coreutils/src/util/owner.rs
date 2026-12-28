//! User and group names from `/etc/passwd` and `/etc/group`.

use alloc::collections::BTreeMap;

use fe_ulib::fs;
use fe_ulib::prelude::*;

/// The names of users and groups, read once.
pub struct Names {
    users: BTreeMap<u32, String>,
    groups: BTreeMap<u32, String>,
    user_groups: BTreeMap<u32, u32>,
}

/// Lines of `name:x:id:...`, the fields that matter being the first, third and
/// fourth.
fn entries(path: &str) -> Vec<(String, u32, Option<u32>)> {
    // Without the file there are only numbers, which is not an error.
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let id = fields.nth(1)?.parse().ok()?;
            let second = fields.next().and_then(|g| g.parse().ok());
            (!name.is_empty() && !name.starts_with('#')).then(|| (name.into(), id, second))
        })
        .collect()
}

impl Names {
    /// Read both files.
    pub fn load() -> Names {
        let mut users = BTreeMap::new();
        let mut groups = BTreeMap::new();
        let mut user_groups = BTreeMap::new();
        for (name, id, group) in entries("/etc/passwd") {
            users.entry(id).or_insert(name);
            if let Some(group) = group {
                user_groups.entry(id).or_insert(group);
            }
        }
        for (name, id, _) in entries("/etc/group") {
            groups.entry(id).or_insert(name);
        }
        Names {
            users,
            groups,
            user_groups,
        }
    }

    /// The name of a user, or the number.
    pub fn user(&self, id: u32) -> String {
        self.users
            .get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    /// The name of a group, or the number.
    pub fn group(&self, id: u32) -> String {
        self.groups
            .get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    /// The number of a user given by name or number.
    pub fn user_id(&self, name: &str) -> Option<u32> {
        self.users
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(id, _)| *id)
            .or_else(|| name.parse().ok().filter(|&id| id != u32::MAX))
    }

    /// The number of a group given by name or number.
    pub fn group_id(&self, name: &str) -> Option<u32> {
        self.groups
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(id, _)| *id)
            .or_else(|| name.parse().ok().filter(|&id| id != u32::MAX))
    }

    /// The login group of a user.
    pub fn login_group(&self, user: u32) -> Option<u32> {
        self.user_groups.get(&user).copied()
    }
}
