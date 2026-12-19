//! Build-script helper for brand profiles ("one network, many faces").
//!
//! A brand lives in `brands/<name>/brand.json` at the repository root (see
//! `brands/README.md`). Call [`emit_build_env`] from a `build.rs`; the crate
//! being built can then read the identity with `env!("BRAND_NAME")` etc.
//!
//! The brand is chosen with the `SATCHEL_BRAND` environment variable and
//! defaults to `satchel`, so an ordinary build is unchanged.

use std::path::PathBuf;

/// The environment variable that selects the brand.
pub const BRAND_VAR: &str = "SATCHEL_BRAND";
/// The brand built when [`BRAND_VAR`] is unset.
pub const DEFAULT_BRAND: &str = "satchel";

/// The validated identity of one brand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brand {
    pub name: String,
    pub identifier: String,
    pub port_mainnet: u16,
    pub port_testnet: u16,
    pub port_regtest: u16,
    pub update_repo: String,
    pub user_agent: String,
}

/// `<repo>/brands`.
pub fn brands_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../brands")
}

/// Parse and validate a `brand.json` document.
pub fn parse(json: &str) -> Result<Brand, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let text = |key: &str| -> Result<String, String> {
        match v.get(key).and_then(|x| x.as_str()) {
            Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
            _ => Err(format!("missing or empty string field {key:?}")),
        }
    };
    let port = |net: &str| -> Result<u16, String> {
        v.get("ports")
            .and_then(|p| p.get(net))
            .and_then(|x| x.as_u64())
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| format!("ports.{net} must be a port number"))
    };
    let brand = Brand {
        name: text("name")?,
        identifier: text("identifier")?,
        port_mainnet: port("mainnet")?,
        port_testnet: port("testnet")?,
        port_regtest: port("regtest")?,
        update_repo: text("update_repo")?,
        user_agent: text("user_agent")?,
    };
    // The identifier becomes a directory name and a bundle id.
    if !brand
        .identifier
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(format!(
            "identifier {:?} may only contain letters, digits, '.' and '-'",
            brand.identifier
        ));
    }
    if brand
        .update_repo
        .split('/')
        .filter(|s| !s.is_empty())
        .count()
        != 2
    {
        return Err(format!(
            "update_repo {:?} must be \"owner/repo\"",
            brand.update_repo
        ));
    }
    let ports = [brand.port_mainnet, brand.port_testnet, brand.port_regtest];
    if ports[0] == ports[1] || ports[0] == ports[2] || ports[1] == ports[2] {
        return Err("the three network ports must differ".to_string());
    }
    Ok(brand)
}

/// Load the brand selected by [`BRAND_VAR`].
pub fn load_selected() -> Result<Brand, String> {
    let name = std::env::var(BRAND_VAR)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BRAND.to_string());
    let path = brands_dir().join(&name).join("brand.json");
    let json = std::fs::read_to_string(&path)
        .map_err(|e| format!("brand {name:?}: reading {}: {e}", path.display()))?;
    parse(&json).map_err(|e| format!("brand {name:?} ({}): {e}", path.display()))
}

/// For `build.rs`: export the selected brand as `BRAND_*` compile-time
/// variables and rebuild when the selection or its file changes. Fails the
/// build on a missing or invalid brand.
pub fn emit_build_env() {
    println!("cargo:rerun-if-env-changed={BRAND_VAR}");
    println!("cargo:rerun-if-changed={}", brands_dir().display());
    let brand = match load_selected() {
        Ok(b) => b,
        Err(e) => panic!("{e}"),
    };
    let set = |key: &str, value: &dyn std::fmt::Display| {
        println!("cargo:rustc-env={key}={value}");
    };
    set("BRAND_NAME", &brand.name);
    set("BRAND_IDENTIFIER", &brand.identifier);
    set("BRAND_PORT_MAINNET", &brand.port_mainnet);
    set("BRAND_PORT_TESTNET", &brand.port_testnet);
    set("BRAND_PORT_REGTEST", &brand.port_regtest);
    set("BRAND_UPDATE_REPO", &brand.update_repo);
    set("BRAND_USER_AGENT", &brand.user_agent);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_brand_is_satchel_with_its_historic_identity() {
        let json = std::fs::read_to_string(brands_dir().join("satchel/brand.json")).unwrap();
        let b = parse(&json).unwrap();
        assert_eq!(b.name, "Satchel");
        assert_eq!(b.identifier, "org.pocx.satchel");
        assert_eq!(
            (b.port_mainnet, b.port_testnet, b.port_regtest),
            (9737, 9738, 9739)
        );
        assert_eq!(b.update_repo, "PoC-Consortium/satchel");
        assert_eq!(b.user_agent, "Satchel-PoCX-Wallet");
    }

    #[test]
    fn every_shipped_brand_is_valid_and_brands_do_not_collide() {
        let mut seen: Vec<Brand> = Vec::new();
        for entry in std::fs::read_dir(brands_dir()).unwrap() {
            let dir = entry.unwrap().path();
            let file = dir.join("brand.json");
            if !file.is_file() {
                continue;
            }
            let b = parse(&std::fs::read_to_string(&file).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            for other in &seen {
                assert_ne!(b.identifier, other.identifier, "identifier reused");
                for p in [b.port_mainnet, b.port_testnet, b.port_regtest] {
                    assert!(
                        ![other.port_mainnet, other.port_testnet, other.port_regtest].contains(&p),
                        "{} and {} share port {p}",
                        b.name,
                        other.name
                    );
                }
            }
            seen.push(b);
        }
        assert!(!seen.is_empty());
    }

    #[test]
    fn invalid_brands_are_rejected() {
        let ok = r#"{"name":"X","identifier":"org.x.y","ports":{"mainnet":1,"testnet":2,"regtest":3},
                     "update_repo":"a/b","user_agent":"x"}"#;
        assert!(parse(ok).is_ok());
        assert!(parse(&ok.replace("org.x.y", "org x/y")).is_err());
        assert!(parse(&ok.replace("\"a/b\"", "\"nope\"")).is_err());
        assert!(parse(&ok.replace("\"testnet\":2", "\"testnet\":1")).is_err());
        assert!(parse(&ok.replace("\"name\":\"X\"", "\"name\":\"\"")).is_err());
    }
}
