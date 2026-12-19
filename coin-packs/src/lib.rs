//! Coin packs: one folder per coin (`coins/<id>/coin.toml` + icon).
//!
//! - **Shipped** packs are listed in `coins/index.toml` and embedded here at
//!   compile time ([`SHIPPED`]). Every client built from a release therefore
//!   holds identical definitions for them.
//! - **User** packs are folders a user drops into the app's `coins/`
//!   directory ([`load_user_packs`]). They are loaded as *unofficial*: the
//!   user vouches for them. A user pack can never replace a shipped coin.
//!
//! This crate only locates and carries pack files. Parsing lives with the
//! consumers: the engine reads the chain and swap facts, the app reads the
//! connection defaults and the icon.

use std::path::{Path, PathBuf};

/// The definition file inside a pack folder.
pub const PACK_FILE: &str = "coin.toml";
/// The folder (under an app's config dir) that holds user packs.
pub const USER_DIR: &str = "coins";

/// A coin's icon file.
#[derive(Debug, Clone, Copy)]
pub struct Icon {
    pub file_name: &'static str,
    pub bytes: &'static [u8],
}

/// A shipped coin pack, embedded at compile time.
#[derive(Debug, Clone, Copy)]
pub struct Pack {
    /// The coin id (= the folder name = `coin_id` in the file).
    pub id: &'static str,
    /// The `coin.toml` document.
    pub toml: &'static str,
    pub icon: Option<Icon>,
}

include!(concat!(env!("OUT_DIR"), "/shipped.rs"));

/// The shipped pack for `id`, if any.
pub fn shipped(id: &str) -> Option<&'static Pack> {
    SHIPPED.iter().find(|p| p.id == id)
}

/// A pack found in a user directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPack {
    /// The folder name; the consumer checks it against `coin_id` in the file.
    pub id: String,
    /// The pack folder (icons resolve relative to it).
    pub dir: PathBuf,
    /// The `coin.toml` document.
    pub toml: String,
}

/// What [`load_user_packs`] found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UserPacks {
    /// Usable packs, sorted by id.
    pub packs: Vec<UserPack>,
    /// Folders skipped because a shipped coin already has that id.
    pub shadowed: Vec<String>,
}

/// Scan `dir` for user packs: every sub-folder holding a `coin.toml`. A
/// missing directory is simply empty. Folders whose name is a shipped coin id
/// are reported in `shadowed` and not loaded.
pub fn load_user_packs(dir: &Path) -> UserPacks {
    let mut found = UserPacks::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let pack_dir = entry.path();
        let Some(id) = pack_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(toml) = std::fs::read_to_string(pack_dir.join(PACK_FILE)) else {
            continue;
        };
        if shipped(id).is_some() {
            found.shadowed.push(id.to_string());
        } else {
            found.packs.push(UserPack {
                id: id.to_string(),
                dir: pack_dir.clone(),
                toml,
            });
        }
    }
    found.packs.sort_by(|a, b| a.id.cmp(&b.id));
    found.shadowed.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_packs_are_embedded_in_index_order() {
        let ids: Vec<_> = SHIPPED.iter().map(|p| p.id).collect();
        assert_eq!(&ids[..2], ["btcx", "btc"], "the two flagship coins lead");
        for pack in SHIPPED {
            assert!(pack.toml.contains(&format!("coin_id = \"{}\"", pack.id)));
            assert!(pack.icon.is_some(), "{} ships an icon", pack.id);
        }
        assert!(shipped("ltc").is_some());
        assert!(shipped("nope").is_none());
    }

    #[test]
    fn user_packs_load_and_cannot_shadow_shipped_coins() {
        let dir = std::env::temp_dir().join(format!("coin-packs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (id, body) in [("zzz", "coin_id = \"zzz\""), ("aaa", "coin_id = \"aaa\"")] {
            std::fs::create_dir_all(dir.join(id)).unwrap();
            std::fs::write(dir.join(id).join(PACK_FILE), body).unwrap();
        }
        // A folder named like a shipped coin, and one without a pack file.
        std::fs::create_dir_all(dir.join("btc")).unwrap();
        std::fs::write(dir.join("btc").join(PACK_FILE), "coin_id = \"btc\"").unwrap();
        std::fs::create_dir_all(dir.join("empty")).unwrap();

        let found = load_user_packs(&dir);
        let ids: Vec<_> = found.packs.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["aaa", "zzz"]);
        assert_eq!(found.shadowed, ["btc"]);
        assert_eq!(found.packs[0].dir, dir.join("aaa"));

        assert_eq!(load_user_packs(&dir.join("missing")), UserPacks::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
