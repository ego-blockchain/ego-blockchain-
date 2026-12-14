use base64::Engine as _;
use serde_json::{json, Value};

type RpcResult = Result<Value, (i32, String)>;

pub const METHODS: &[&str] = &["eo.name", "eo.site", "eo.file"];
pub const CHUNK_BYTES: usize = 256 * 1024;
const NOT_REACHED: i32 = -32004;

fn bad(msg: &str) -> (i32, String) {
    (-32602, msg.to_string())
}

fn name_param(params: &Value) -> Result<String, (i32, String)> {
    let name = params["name"].as_str().unwrap_or("").trim().trim_end_matches(".eo").to_ascii_lowercase();
    if crate::eo_names::valid_name(&name) {
        Ok(name)
    } else {
        Err(bad("A .eo name has 3 to 63 lowercase letters, digits or hyphens."))
    }
}

pub async fn dispatch(method: &str, params: &Value) -> Option<RpcResult> {
    Some(match method {
        "eo.name" => eo_name(params).await,
        "eo.site" => eo_site(params).await,
        "eo.file" => eo_file(params).await,
        _ => return None,
    })
}

async fn eo_name(params: &Value) -> RpcResult {
    let name = name_param(params)?;
    let rec = crate::eo_web::chain_record(&name).await.map_err(|e| (NOT_REACHED, e))?;
    tokio::task::spawn_blocking(move || {
        let now = chrono::Utc::now().timestamp();
        let rec = rec.filter(|r| now <= r.expires_at);
        let next = crate::chain_db::latest_block_info().0.saturating_add(1);
        json!({
            "name": name,
            "owner": rec.as_ref().map(|r| r.owner.clone()),
            "expires_at": rec.as_ref().map(|r| r.expires_at),
            "since_height": rec.as_ref().map(|r| r.since_height),
            "switched_on": crate::eo_names::active_at(next),
            "synced": crate::eo_names::synced(),
        })
    })
    .await
    .map_err(|e| (-32603, e.to_string()))
}

async fn eo_site(params: &Value) -> RpcResult {
    let name = name_param(params)?;
    let (_, owner, manifest) = crate::eo_web::resolve(&name, false).await.map_err(|(_, _, msg)| (NOT_REACHED, msg))?;
    Ok(json!({ "owner": owner, "manifest": manifest }))
}

async fn eo_file(params: &Value) -> RpcResult {
    let name = name_param(params)?;
    let cid = params["cid"].as_str().unwrap_or("").to_string();
    let offset = params["offset"].as_u64().unwrap_or(0);
    let (me, owner, manifest) = crate::eo_web::resolve(&name, false).await.map_err(|(_, _, msg)| (NOT_REACHED, msg))?;
    if !manifest.files.iter().any(|f| f.cid == cid) {
        return Err(bad("That file is not part of this site."));
    }
    let c = cid.clone();
    let ranged = tokio::task::spawn_blocking(move || crate::eo_web::read_range(&c, offset, CHUNK_BYTES)).await.ok().flatten();
    let (total, chunk) = match ranged {
        Some(r) => r,
        None => {
            let data = crate::eo_web::fetch(&me, &owner, &name, &cid)
                .await
                .ok_or((NOT_REACHED, "No computer that keeps this file answered yet.".to_string()))?;
            let start = (offset as usize).min(data.len());
            let end = (start + CHUNK_BYTES).min(data.len());
            (data.len() as u64, data[start..end].to_vec())
        }
    };
    let start = offset.min(total);
    let end = start + chunk.len() as u64;
    Ok(json!({
        "cid": cid,
        "size": total,
        "offset": start,
        "data_b64": base64::engine::general_purpose::STANDARD.encode(&chunk),
        "done": end >= total,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_and_checked() {
        assert_eq!(name_param(&json!({"name": "MyShop.eo"})).unwrap(), "myshop");
        assert_eq!(name_param(&json!({"name": " my-shop "})).unwrap(), "my-shop");
        assert!(name_param(&json!({"name": "ab"})).is_err());
        assert!(name_param(&json!({"name": "a.b.eo"})).is_err());
        assert!(name_param(&json!({})).is_err());
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn fixed_vectors_for_the_phone() {
        let kp = ego_core::KeyPair::from_bytes(&[5; 32]).unwrap();
        let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().unwrap();
        let owner = crate::market_chain::address_of(&pk);
        let index = b"<h1>hello</h1>";
        let cid = crate::commands::hosting::cid_of(index);
        let mut m = crate::site_mirror::SiteManifest {
            owner: owner.clone(),
            name: "myshop".into(),
            domain: "myshop.eo".into(),
            files: vec![crate::site_mirror::MirrorFile {
                path: "/index.html".into(),
                cid: cid.clone(),
                mime: "text/html".into(),
                size: index.len() as u64,
            }],
            updated_at: 1_800_000_000,
            ..Default::default()
        };
        m.pubkey = hex::encode(pk);
        let bytes = crate::site_mirror::signing_bytes(&m);
        m.signature = hex::encode(kp.sign_ed25519(&bytes).as_bytes());
        assert!(crate::site_mirror::signed_by_owner(&m));
        assert_eq!(cid, "egocid14b64d9ef9cb1a5a7dd619bc4400576dfda77d4db8ba4370a3b4d1e0175b0974d");
        assert_eq!(m.pubkey, "6e7a1cdd29b0b78fd13af4c5598feff4ef2a97166e3ca6f2e4fbfccd80505bf1");
        assert_eq!(owner, "egot1yruwq2gw9jq7gzn6dedlpf5ce4tw4tekxyn2mqgg");
        assert_eq!(
            m.signature,
            "d642c1c723afbb38da5e9ae6c7d90a0cf344b16b2aecf2348bd122fa8f82391a980b78180874cad2b4fb3e450518c67d8f9d0fabd67d3ca2874290e9dc2da00e"
        );
    }
}
