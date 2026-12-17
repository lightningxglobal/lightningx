use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

#[derive(Deserialize)]
pub struct Catalog {
    features: Vec<Feature>,
    pub roles: BTreeMap<String, Value>,
}
#[derive(Deserialize)]
struct Feature {
    id: String,
    read: Vec<String>,
    write: Vec<String>,
    #[serde(rename = "readOnly")]
    read_only: bool,
    #[serde(rename = "writeOnly")]
    write_only: bool,
    #[serde(rename = "noGrant")]
    no_grant: bool,
    #[serde(rename = "compiledOnly")]
    compiled_only: bool,
}

pub static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../contracts/features.json"))
        .expect("invalid permission catalog")
});
pub struct Grants {
    pub features: Vec<Value>,
    pub permissions: BTreeSet<String>,
}

pub fn effective(roles: &[Value]) -> Result<Grants> {
    let mut tiers = BTreeMap::new();
    for role in roles {
        for (id, tier) in role.as_object().ok_or_else(|| anyhow!("invalid role"))? {
            let feature = CATALOG
                .features
                .iter()
                .find(|f| &f.id == id)
                .ok_or_else(|| anyhow!("unknown feature"))?;
            let level = match tier.as_str() {
                Some("none") => continue,
                Some("read") if !feature.write_only => 1,
                Some("write") if !feature.read_only => 2,
                _ => anyhow::bail!("invalid tier"),
            };
            ensure!(!feature.no_grant, "reserved feature");
            let current = tiers.entry(id).or_insert(0);
            *current = level.max(*current);
        }
    }
    let mut grants = Grants {
        features: vec![],
        permissions: BTreeSet::new(),
    };
    for f in &CATALOG.features {
        if f.id == "pending.cancel" {
            continue;
        }
        if let Some(&level) = tiers.get(&f.id) {
            grants.permissions.extend(f.read.iter().cloned());
            if level == 2 {
                grants.permissions.extend(f.write.iter().cloned());
            }
            grants
                .features
                .push(json!({"id":f.id,"tier":if level==2 {"write"}else{"read"}}));
        }
    }
    Ok(grants)
}

pub fn customizable(id: &str) -> bool {
    CATALOG
        .features
        .iter()
        .any(|f| f.id == id && !f.no_grant && !f.compiled_only)
}
