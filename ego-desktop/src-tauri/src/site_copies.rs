use crate::p2p::P2PMessage;
use crate::site_mirror::SiteManifest;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const ANSWER_WAIT: Duration = Duration::from_secs(12);
const RESEND_AFTER: Duration = Duration::from_secs(4);
const POLL: Duration = Duration::from_millis(250);
const LATE_ANSWER_SECS: i64 = 300;
const FRESH_SECS: i64 = 300;
const CHECKS_AT_ONCE: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CopyAnswer {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub holder: String,
    pub updated_at: i64,
    pub have: u32,
    pub total: u32,
    pub pubkey: String,
    pub signature: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyState {
    Full,
    Partial,
    Older,
    Missing,
    NoAnswer,
}

#[derive(Debug, Clone, Serialize)]
pub struct CopyHolder {
    pub address: String,
    pub plan: bool,
    pub state: CopyState,
    pub have: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SiteCopies {
    pub files: u32,
    pub plan_active: bool,
    pub full: u32,
    pub holders: Vec<CopyHolder>,
    pub checked_at: i64,
}

struct Ask {
    id: String,
    at: i64,
    asked: HashSet<String>,
    got: HashMap<String, CopyAnswer>,
}

fn asks() -> &'static Mutex<HashMap<String, Ask>> {
    static M: OnceLock<Mutex<HashMap<String, Ask>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn slots() -> &'static tokio::sync::Semaphore {
    static S: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    S.get_or_init(|| tokio::sync::Semaphore::new(CHECKS_AT_ONCE))
}

fn valid_site(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn answer_bytes(a: &CopyAnswer) -> Vec<u8> {
    format!(
        "ego/site-copies/v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        a.id, a.owner, a.name, a.holder, a.updated_at, a.have, a.total
    )
    .into_bytes()
}

pub fn answer_signed(a: &CopyAnswer) -> bool {
    crate::sharding::signed_by(&a.holder, &a.pubkey, &a.signature, &answer_bytes(a))
}

fn count(m: &SiteManifest, has: impl Fn(&str) -> bool) -> (u32, u32) {
    (m.files.iter().filter(|f| has(&f.cid)).count() as u32, m.files.len() as u32)
}

pub fn answer(id: &str, owner: &str, name: &str) -> Option<CopyAnswer> {
    if !valid_id(id) || !valid_site(name) || !crate::eo_names::valid_addr(owner) {
        return None;
    }
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() || me == owner {
        return None;
    }
    let sharing = crate::eo_web::sharing();
    let kept = crate::site_mirror::kept_manifest(owner, name);
    let visited = sharing.then(|| crate::eo_web::load_cached(name)).flatten().filter(|m| m.owner == owner);
    let newest = [kept, visited].into_iter().flatten().max_by_key(|m| m.updated_at);
    let (updated_at, have, total) = match newest {
        Some(m) => {
            let (have, total) = count(&m, |cid| {
                crate::site_mirror::keeps_file(owner, cid) || (sharing && crate::eo_web::has_cached(cid))
            });
            (m.updated_at, have, total)
        }
        None => (0, 0, 0),
    };
    let mut a = CopyAnswer {
        id: id.to_string(),
        owner: owner.to_string(),
        name: name.to_string(),
        holder: me,
        updated_at,
        have,
        total,
        ..CopyAnswer::default()
    };
    let (pubkey, signature) = crate::sharding::sign_as_node(&answer_bytes(&a))?;
    a.pubkey = pubkey;
    a.signature = signature;
    Some(a)
}

fn take(map: &mut HashMap<String, Ask>, a: CopyAnswer, now: i64) -> bool {
    let Some(ask) = map.get_mut(&a.name) else { return false };
    if ask.id != a.id || now - ask.at > LATE_ANSWER_SECS || !ask.asked.contains(&a.holder) || ask.got.contains_key(&a.holder) {
        return false;
    }
    if !answer_signed(&a) {
        return false;
    }
    ask.got.insert(a.holder.clone(), a);
    true
}

pub fn on_answer(a: CopyAnswer) {
    let me = crate::ledger::Ledger::load().address;
    if a.owner != me {
        return;
    }
    let mut map = asks().lock().unwrap_or_else(|e| e.into_inner());
    take(&mut map, a, chrono::Utc::now().timestamp());
}

fn judge(a: Option<&CopyAnswer>, updated_at: i64, files: u32) -> CopyState {
    match a {
        None => CopyState::NoAnswer,
        Some(a) if a.have == 0 => CopyState::Missing,
        Some(a) if a.updated_at != updated_at => CopyState::Older,
        Some(a) if a.have >= files && a.total == files => CopyState::Full,
        Some(_) => CopyState::Partial,
    }
}

fn summary(hosts: &[String], visitors: &[String], ask: Option<&Ask>, m: &SiteManifest, plan_active: bool) -> SiteCopies {
    let files = m.files.len() as u32;
    let row = |addr: &String, plan: bool| {
        let a = ask.and_then(|k| k.got.get(addr));
        CopyHolder {
            address: addr.clone(),
            plan,
            state: judge(a, m.updated_at, files),
            have: a.map(|a| a.have.min(a.total)).unwrap_or(0),
            total: a.map(|a| a.total).unwrap_or(0),
        }
    };
    let mut holders: Vec<CopyHolder> = hosts.iter().map(|h| row(h, true)).collect();
    holders.extend(
        visitors
            .iter()
            .filter(|v| !hosts.contains(v))
            .map(|v| row(v, false))
            .filter(|h| !matches!(h.state, CopyState::NoAnswer | CopyState::Missing)),
    );
    SiteCopies {
        files,
        plan_active,
        full: holders.iter().filter(|h| h.state == CopyState::Full).count() as u32,
        holders,
        checked_at: ask.map(|k| k.at).unwrap_or(0),
    }
}

pub async fn check(name: String, refresh: bool) -> Result<SiteCopies, String> {
    if !valid_site(&name) {
        return Err("That is not a site name.".into());
    }
    let _slot = slots().acquire().await.map_err(|e| e.to_string())?;
    let n = name.clone();
    let (me, manifest, plan_active, hosts) = tokio::task::spawn_blocking(move || {
        let me = crate::ledger::Ledger::load().address;
        let now = chrono::Utc::now().timestamp();
        let manifest = crate::site_mirror::own_manifest(&me, &n);
        let plan_active = crate::site_mirror::plan_bytes(&me, now) > 0;
        let hosts: Vec<String> = if plan_active {
            crate::chain_db::hosting_plan_hosts(&me).into_iter().filter(|h| *h != me).collect()
        } else {
            Vec::new()
        };
        (me, manifest, plan_active, hosts)
    })
    .await
    .map_err(|e| e.to_string())?;
    let m = manifest.ok_or("This site can't be copied to other computers.")?;
    let now = chrono::Utc::now().timestamp();
    {
        let map = asks().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ask) = map.get(&name).filter(|k| !refresh && now - k.at < FRESH_SECS && hosts.iter().all(|h| k.asked.contains(h))) {
            let visitors: Vec<String> = ask.asked.iter().cloned().collect();
            return Ok(summary(&hosts, &visitors, Some(ask), &m, plan_active));
        }
    }
    let eo = crate::site_mirror::is_eo_domain(&m.domain);
    if eo {
        crate::eo_web::ask_seeds(&name);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let visitors: Vec<String> = if eo {
        crate::eo_web::known_seeds(&name).into_iter().filter(|a| *a != me && !hosts.contains(a)).collect()
    } else {
        Vec::new()
    };
    let everyone: Vec<String> = hosts.iter().chain(visitors.iter()).cloned().collect();
    let id = hex::encode(rand::random::<[u8; 16]>());
    asks().lock().unwrap_or_else(|e| e.into_inner()).insert(
        name.clone(),
        Ask { id: id.clone(), at: now, asked: everyone.iter().cloned().collect(), got: HashMap::new() },
    );
    let silent = || -> Vec<String> {
        let map = asks().lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&name).filter(|k| k.id == id) {
            Some(k) => everyone.iter().filter(|a| !k.got.contains_key(*a)).cloned().collect(),
            None => Vec::new(),
        }
    };
    if !everyone.is_empty() {
        let msg = P2PMessage::SiteCopiesQuery {
            id: id.clone(),
            owner: me.clone(),
            name: name.clone(),
            requester_addr: me.clone(),
            requester_endpoint: crate::p2p::get_public_endpoint().await,
        };
        let send = |to: Vec<String>, last: bool| {
            let (me, msg) = (me.clone(), msg.clone());
            tokio::spawn(async move { crate::eo_web::send_all(&me, &to, &msg, last).await });
        };
        send(everyone.clone(), false);
        let started = tokio::time::Instant::now();
        let mut resent = false;
        while started.elapsed() < ANSWER_WAIT {
            tokio::time::sleep(POLL).await;
            let left = silent();
            if left.is_empty() {
                break;
            }
            if !resent && started.elapsed() >= RESEND_AFTER {
                resent = true;
                send(left, true);
            }
        }
    }
    let map = asks().lock().unwrap_or_else(|e| e.into_inner());
    Ok(summary(&hosts, &visitors, map.get(&name), &m, plan_active))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_mirror::MirrorFile;

    fn manifest(files: usize, updated_at: i64) -> SiteManifest {
        SiteManifest {
            files: (0..files).map(|i| MirrorFile { cid: format!("c{i}"), ..MirrorFile::default() }).collect(),
            updated_at,
            ..SiteManifest::default()
        }
    }

    fn signed(seed: u8, id: &str, have: u32) -> CopyAnswer {
        let kp = ego_core::KeyPair::from_bytes(&[seed; 32]).unwrap();
        let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().unwrap();
        let mut a = CopyAnswer {
            id: id.into(),
            owner: "egot1owner".into(),
            name: "shop".into(),
            holder: crate::market_chain::address_of(&pk),
            updated_at: 10,
            have,
            total: 3,
            pubkey: hex::encode(pk),
            signature: String::new(),
        };
        a.signature = hex::encode(kp.sign_ed25519(&answer_bytes(&a)).as_bytes());
        a
    }

    fn asked(id: &str, who: &[&CopyAnswer]) -> HashMap<String, Ask> {
        let ask = Ask { id: id.into(), at: 1_000, asked: who.iter().map(|a| a.holder.clone()).collect(), got: HashMap::new() };
        HashMap::from([("shop".to_string(), ask)])
    }

    #[test]
    fn only_signed_answers_to_this_question_count() {
        let a = signed(1, "q1", 3);
        let stranger = signed(2, "q1", 3);
        let mut map = asked("q1", &[&a]);
        assert!(!take(&mut map, stranger, 1_001), "a computer that was not asked");
        assert!(!take(&mut map, signed(1, "q0", 3), 1_001), "an answer to an older question");
        let mut lie = signed(1, "q1", 1);
        lie.have = 3;
        assert!(!take(&mut map, lie, 1_001), "a changed count breaks the signature");
        assert!(!take(&mut map, a.clone(), 1_001 + LATE_ANSWER_SECS), "too late");
        assert!(take(&mut map, a.clone(), 1_001));
        assert!(!take(&mut map, a, 1_002), "each computer counts once");
    }

    #[test]
    fn a_copy_is_full_only_with_every_file_of_the_current_version() {
        let at = |updated_at, have, total| CopyAnswer { updated_at, have, total, ..CopyAnswer::default() };
        assert_eq!(judge(None, 10, 3), CopyState::NoAnswer);
        assert_eq!(judge(Some(&at(10, 3, 3)), 10, 3), CopyState::Full);
        assert_eq!(judge(Some(&at(10, 2, 3)), 10, 3), CopyState::Partial);
        assert_eq!(judge(Some(&at(9, 3, 3)), 10, 3), CopyState::Older);
        assert_eq!(judge(Some(&at(0, 0, 0)), 10, 3), CopyState::Missing);
        assert_eq!(count(&manifest(3, 10), |c| c != "c1"), (2, 3));
    }

    #[test]
    fn plan_computers_are_always_listed_and_silent_visitors_are_not() {
        let (full, part) = (signed(1, "q1", 3), signed(2, "q1", 2));
        let mut map = asked("q1", &[&full, &part]);
        assert!(take(&mut map, full.clone(), 1_001) && take(&mut map, part.clone(), 1_001));
        let s = summary(&[full.holder.clone(), "quiet-host".into()], &[part.holder.clone(), "quiet-visitor".into()], map.get("shop"), &manifest(3, 10), true);
        assert_eq!((s.full, s.files, s.holders.len()), (1, 3, 3));
        assert_eq!(s.holders[1].state, CopyState::NoAnswer);
        assert!(!s.holders[2].plan && s.holders[2].state == CopyState::Partial && s.holders[2].have == 2);
    }

    #[test]
    fn questions_cannot_name_a_path_or_forge_a_line() {
        assert!(valid_site("my-shop") && !valid_site("../x") && !valid_site("a\nb") && !valid_site(""));
        assert!(valid_id(&"a".repeat(32)) && !valid_id("short") && !valid_id(&"\n".repeat(32)));
    }
}
