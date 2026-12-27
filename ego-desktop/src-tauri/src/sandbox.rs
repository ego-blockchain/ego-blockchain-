//! Per-reservation compute isolation via Docker.
//!
//! Each active rental gets its own Docker container, resource-capped to exactly
//! what the buyer paid for (`--cpus`, `--memory`, `--gpus`). Renter commands run
//! *inside* that container, so:
//!   * the renter cannot touch the provider host (isolation), and
//!   * usage metering (`docker stats`) reflects the renter's own workload,
//!     not the whole machine.
//!
//! On Linux this is backed by kernel cgroups directly; on Windows/macOS Docker
//! Desktop provides the same limits through its Linux VM.

use crate::chain_db::ComputeReservation;
use std::process::Output;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

pub const APP_PORTS: [u16; 3] = [8888, 7860, 8000];

static IMAGE_PULLED: AtomicBool = AtomicBool::new(false);

/// Linux base image every sandbox runs. Override with `EGO_SANDBOX_IMAGE`.
/// Defaults to a slim Python so the built-in "AI workspace" actions work.
const DEFAULT_IMAGE: &str = "python:3.12-slim";

/// 0 = unknown, 1 = available, 2 = unavailable. Cached after first probe so we
/// don't shell out to `docker` on every metrics poll.
static DOCKER_STATE: AtomicU8 = AtomicU8::new(0);

fn image() -> String {
    std::env::var("EGO_SANDBOX_IMAGE").unwrap_or_else(|_| DEFAULT_IMAGE.to_string())
}

/// Docker object names must match [a-zA-Z0-9][a-zA-Z0-9_.-]*. Reservation ids are
/// UUIDs, but sanitise defensively in case of attestation-supplied ids.
fn safe(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect()
}

const RENT_NETWORK: &str = "ego-rentnet";
const GUARD_IMAGE: &str = "ego-netguard:1";
const GUARD_LABEL: &str = "ego.netguard=1";
const GUARD_DOCKERFILE: &str = "FROM alpine:3.20\nRUN apk add --no-cache iptables ip6tables\n";
const BLOCKED_V4: [&str; 9] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "0.0.0.0/8",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

pub fn guard_script() -> String {
    let mut lines = vec![
        "set -e".to_string(),
        "iptables -F OUTPUT".to_string(),
        "iptables -A OUTPUT -o lo -j ACCEPT".to_string(),
        "iptables -A OUTPUT -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT".to_string(),
    ];
    for net in BLOCKED_V4 {
        lines.push(format!("iptables -A OUTPUT -d {net} -j REJECT"));
    }
    lines.push("ip6tables -F OUTPUT 2>/dev/null || true".to_string());
    lines.push("ip6tables -A OUTPUT -o lo -j ACCEPT 2>/dev/null || true".to_string());
    lines.push("ip6tables -A OUTPUT -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT 2>/dev/null || true".to_string());
    lines.push("ip6tables -A OUTPUT -j REJECT 2>/dev/null || true".to_string());
    lines.push("iptables -S OUTPUT".to_string());
    lines.join("\n")
}

pub fn guard_holds(rules: &str) -> bool {
    BLOCKED_V4.iter().all(|net| rules.lines().any(|l| l.contains(&format!("-d {net}")) && l.contains("REJECT")))
}

fn ensure_network() -> Result<(), String> {
    let exists = std::process::Command::new("docker")
        .args(["network", "inspect", RENT_NETWORK])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if exists {
        return Ok(());
    }
    let out = std::process::Command::new("docker")
        .args(["network", "create", "--driver", "bridge", "-o", "com.docker.network.bridge.enable_icc=false", RENT_NETWORK])
        .output()
        .map_err(|e| format!("docker network create failed to spawn: {e}"))?;
    if out.status.success() || String::from_utf8_lossy(&out.stderr).contains("already exists") {
        Ok(())
    } else {
        Err(format!("could not create the rental network: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn ensure_guard_image() -> Result<(), String> {
    let present = std::process::Command::new("docker")
        .args(["image", "inspect", GUARD_IMAGE])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if present {
        return Ok(());
    }
    use std::io::Write as _;
    let mut child = std::process::Command::new("docker")
        .args(["build", "-t", GUARD_IMAGE, "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("docker build failed to spawn: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(GUARD_DOCKERFILE.as_bytes()).map_err(|e| format!("docker build: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("docker build: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("could not build the network guard: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn lock_down_network(name: &str) -> Result<(), String> {
    ensure_guard_image()?;
    let target = format!("container:{name}");
    let script = guard_script();
    let out = std::process::Command::new("docker")
        .args([
            "run", "--rm",
            "--network", target.as_str(),
            "--cap-drop", "ALL",
            "--cap-add", "NET_ADMIN",
            "--cap-add", "NET_RAW",
            GUARD_IMAGE,
            "sh", "-c", script.as_str(),
        ])
        .output()
        .map_err(|e| format!("network guard failed to spawn: {e}"))?;
    let rules = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && guard_holds(&rules) {
        Ok(())
    } else {
        Err(format!(
            "could not shut the rental off from this computer's home network: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn guarded(name: &str) -> bool {
    std::process::Command::new("docker")
        .args(["inspect", "-f", "{{index .Config.Labels \"ego.netguard\"}}", name])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false)
}

fn container_name(reservation_id: &str) -> String { format!("ego-rent-{}", safe(reservation_id)) }
fn volume_name(reservation_id: &str)    -> String { format!("ego-rent-{}-ws", safe(reservation_id)) }

/// Whether a Docker daemon is reachable. Result is cached process-wide.
pub fn docker_available() -> bool {
    match DOCKER_STATE.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let ok = std::process::Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    DOCKER_STATE.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
    ok
}

/// Whether this machine has an NVIDIA GPU reachable via nvidia-smi.
fn nvidia_smi_works() -> bool {
    std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output()
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

/// Whether the local Docker daemon exposes an NVIDIA GPU runtime, i.e. whether
/// `docker run --gpus ...` can actually inject a GPU into a container.
fn docker_gpu_runtime() -> bool {
    std::process::Command::new("docker")
        .args(["info", "--format", "{{json .Runtimes}}"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("nvidia"))
        .unwrap_or(false)
}

/// Returns Ok(()) only if this machine can genuinely serve a GPU rental, so a
/// provider is never allowed to list GPU capacity it can't actually deliver.
/// Needs an NVIDIA GPU *and* Docker's NVIDIA runtime, so `--gpus` works inside
/// the Linux container. macOS can never pass a GPU into a container.
pub fn gpu_deliverable() -> Result<(), String> {
    if !docker_available() {
        return Err(NO_DOCKER.into());
    }
    if !nvidia_smi_works() {
        return Err("no NVIDIA GPU detected (nvidia-smi unavailable). Docker can only pass through NVIDIA GPUs.".into());
    }
    if !docker_gpu_runtime() {
        return Err("Docker has no GPU runtime. Install the NVIDIA Container Toolkit (Linux) or enable WSL2 GPU support (Windows). macOS cannot pass a GPU into containers.".into());
    }
    Ok(())
}

pub const NO_DOCKER: &str = "Docker is not running on this machine. Renters' commands only ever run inside a Docker sandbox, \
    so install Docker Desktop (or Docker Engine on Linux), start it, and try again.";

fn container_running(name: &str) -> bool {
    std::process::Command::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", name])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

/// Pull the base image ahead of first use so the initial `EXEC` doesn't block on
/// a multi-second image download. Safe to call repeatedly (no-op if cached).
pub fn prewarm_image() {
    if !docker_available() || IMAGE_PULLED.swap(true, Ordering::SeqCst) { return; }
    let pulled = std::process::Command::new("docker").args(["pull", &image()]).output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !pulled {
        IMAGE_PULLED.store(false, Ordering::SeqCst);
    }
}

/// Create the reservation's container if it isn't already running, capped to the
/// rented CPU/RAM/GPU. Idempotent. Returns the container name on success.
pub fn ensure_container(res: &ComputeReservation) -> Result<String, String> {
    let name = container_name(&res.reservation_id);
    if container_running(&name) && guarded(&name) {
        return Ok(name);
    }
    ensure_network()?;

    // Clear any stopped leftover with the same name before recreating.
    let _ = std::process::Command::new("docker").args(["rm", "-f", &name]).output();

    let cpus = format!("{}", res.cpu_cores.max(1));
    let mem  = format!("{}g", res.ram_gb.max(1));
    let vol  = format!("{}:/workspace", volume_name(&res.reservation_id));

    let mut args: Vec<String> = vec![
        "run".into(), "-d".into(),
        "--name".into(), name.clone(),
        "--cpus".into(), cpus,
        "--memory".into(), mem,
        "--memory-swap".into(), format!("{}g", res.ram_gb.max(1)), // no extra swap beyond rented RAM
        "--pids-limit".into(), "2048".into(),                       // fork-bomb guard
        "--security-opt".into(), "no-new-privileges".into(),
        "--cap-drop".into(), "NET_RAW".into(),
        "--cap-drop".into(), "NET_ADMIN".into(),
        "--network".into(), RENT_NETWORK.into(),
        "--label".into(), GUARD_LABEL.into(),
        "-w".into(), "/workspace".into(),
        "-v".into(), vol,
    ];
    // Publish common web-app ports to a random localhost host port so the
    // browser tunnel can reach Jupyter/Gradio/generic apps.
    // 127.0.0.1-only: never exposed off the provider machine directly.
    for port in APP_PORTS {
        args.push("-p".into());
        args.push(format!("127.0.0.1::{port}"));
    }
    if res.gpu_count > 0 {
        args.push("--gpus".into());
        args.push(format!("{}", res.gpu_count));
    }
    args.push(image());
    // Keep the container alive so commands can be exec'd into it across calls.
    args.push("sleep".into());
    args.push("infinity".into());

    let out = std::process::Command::new("docker")
        .args(&args)
        .output()
        .map_err(|e| format!("docker run failed to spawn: {e}"))?;

    if !out.status.success() {
        return Err(format!("docker run failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    if let Err(e) = lock_down_network(&name) {
        let _ = std::process::Command::new("docker").args(["rm", "-f", &name]).output();
        return Err(e);
    }
    Ok(name)
}

/// Run a shell command inside the reservation's sandbox. The container is Linux,
/// so commands are interpreted by `/bin/sh` regardless of the provider host OS.
pub fn exec_in(res: &ComputeReservation, command: &str) -> Result<Output, String> {
    let name = ensure_container(res)?;
    std::process::Command::new("docker")
        .args(["exec", &name, "sh", "-c", command])
        .output()
        .map_err(|e| format!("docker exec failed: {e}"))
}

/// Real per-rental usage from `docker stats`. Returns (cpu_pct_of_rental,
/// ram_used_gb, gpu_pct). CPU is normalised to the rented core count so the
/// gauge reads 0-100% of *what the renter paid for*.
pub fn metrics(res: &ComputeReservation) -> Option<(f32, f64, i32)> {
    let name = container_name(&res.reservation_id);
    if !container_running(&name) {
        return None;
    }
    let out = std::process::Command::new("docker")
        .args(["stats", "--no-stream", "--format", "{{.CPUPerc}}|{{.MemUsage}}", &name])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let line = line.trim();
    let (cpu_raw, mem_part) = line.split_once('|')?;

    // CPUPerc is "123.4%", where 100% == one core. Normalise to rented cores.
    let cpu_total = cpu_raw.trim().trim_end_matches('%').parse::<f32>().unwrap_or(0.0);
    let cpu = (cpu_total / res.cpu_cores.max(1) as f32).clamp(0.0, 100.0);

    // MemUsage is "1.23GiB / 13GiB" — take the used side, convert to GB.
    let used = mem_part.split('/').next().unwrap_or("").trim();
    let ram_used_gb = parse_mem_to_gb(used).min(res.ram_gb as f64);

    // GPU utilisation is host-level (the GPU is dedicated to this container when
    // rented), surfaced via nvidia-smi. Per-process GPU accounting is not done.
    let gpu = if res.gpu_count > 0 {
        std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"])
            .output().ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().lines().next()
                .and_then(|l| l.trim().parse::<i32>().ok()))
            .unwrap_or(0)
    } else {
        0
    };
    Some((cpu, ram_used_gb, gpu))
}

fn parse_mem_to_gb(s: &str) -> f64 {
    let s = s.trim();
    let split = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.trim().parse().unwrap_or(0.0);
    match unit.trim().to_ascii_lowercase().as_str() {
        "b"               => n / 1_073_741_824.0,
        "kib" | "kb"      => n / 1_048_576.0,
        "mib" | "mb"      => n / 1024.0,
        "gib" | "gb"      => n,
        "tib" | "tb"      => n * 1024.0,
        _                 => n / 1024.0, // docker default is MiB when unitless
    }
}

/// Restrict an uploaded/downloaded name to a flat, safe filename under
/// /workspace — no path separators, no `..`, only `[A-Za-z0-9._-]`.
fn safe_filename(rel: &str) -> String {
    let base = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    let cleaned: String = base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let trimmed = cleaned.trim_start_matches(['.', '-']).to_string();
    if trimmed.is_empty() { "file".to_string() } else { trimmed }
}

/// Write bytes into the reservation's workspace (`/workspace/<name>`), creating
/// the sandbox if needed. Used for renter file uploads.
pub fn put_file(res: &ComputeReservation, rel: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let name = ensure_container(res)?;
    let fname = safe_filename(rel);
    let mut child = std::process::Command::new("docker")
        .args(["exec", "-i", &name, "sh", "-c", &format!("cat > /workspace/{fname}")])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("docker exec spawn failed: {e}"))?;
    child.stdin.take().ok_or("no stdin handle")?
        .write_all(bytes).map_err(|e| format!("stream to sandbox failed: {e}"))?;
    let out = child.wait_with_output().map_err(|e| format!("docker exec wait failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("write failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// Read a file back out of the reservation's workspace. Used for downloading
/// results. Returns the raw bytes.
pub fn get_file(res: &ComputeReservation, rel: &str) -> Result<Vec<u8>, String> {
    let name = container_name(&res.reservation_id);
    if !container_running(&name) {
        return Err("sandbox is not running".into());
    }
    let fname = safe_filename(rel);
    let out = std::process::Command::new("docker")
        .args(["exec", &name, "sh", "-c", &format!("cat /workspace/{fname}")])
        .output()
        .map_err(|e| format!("docker exec failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("read failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Append bytes to a workspace file (used for chunked uploads after the first
/// chunk, which uses `put_file` to truncate/create).
pub fn append_file(res: &ComputeReservation, rel: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let name = ensure_container(res)?;
    let fname = safe_filename(rel);
    let mut child = std::process::Command::new("docker")
        .args(["exec", "-i", &name, "sh", "-c", &format!("cat >> /workspace/{fname}")])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("docker exec spawn failed: {e}"))?;
    child.stdin.take().ok_or("no stdin handle")?
        .write_all(bytes).map_err(|e| format!("stream to sandbox failed: {e}"))?;
    let out = child.wait_with_output().map_err(|e| format!("docker exec wait failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("append failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// Read a byte range [offset, offset+len) from a workspace file, for chunked
/// downloads. Uses tail/head so it works on the slim base image.
pub fn read_range(res: &ComputeReservation, rel: &str, offset: u64, len: u64) -> Result<Vec<u8>, String> {
    let name = container_name(&res.reservation_id);
    if !container_running(&name) {
        return Err("sandbox is not running".into());
    }
    let fname = safe_filename(rel);
    let script = format!("tail -c +{} /workspace/{} | head -c {}", offset + 1, fname, len);
    let out = std::process::Command::new("docker")
        .args(["exec", &name, "sh", "-c", &script])
        .output()
        .map_err(|e| format!("docker exec failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("read failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// Host port that a published container port maps to (e.g. container 8888 →
/// 127.0.0.1:49xxx). Returns None if the port isn't published or no sandbox.
/// Foundation for the in-browser tunnel; harmless until that ships.
pub fn mapped_port(reservation_id: &str, container_port: u16) -> Option<u16> {
    let name = container_name(reservation_id);
    let out = std::process::Command::new("docker")
        .args(["port", &name, &container_port.to_string()])
        .output().ok()?;
    if !out.status.success() { return None; }
    // Output like "127.0.0.1:49153" (possibly several lines).
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().rsplit(':').next().and_then(|p| p.trim().parse::<u16>().ok()))
}

/// List files in the reservation's workspace as (name, size_bytes).
pub fn list_files(res: &ComputeReservation) -> Result<Vec<(String, u64)>, String> {
    let name = container_name(&res.reservation_id);
    if !container_running(&name) {
        return Err("sandbox is not running".into());
    }
    let script = "cd /workspace 2>/dev/null && for f in *; do [ -f \"$f\" ] && printf '%s\\t%s\\n' \"$(wc -c < \"$f\")\" \"$f\"; done";
    let out = std::process::Command::new("docker")
        .args(["exec", &name, "sh", "-c", script])
        .output()
        .map_err(|e| format!("docker exec failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("list failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((size, fname)) = line.split_once('\t') {
            files.push((fname.to_string(), size.trim().parse::<u64>().unwrap_or(0)));
        }
    }
    Ok(files)
}

/// Tear down a reservation's container and its workspace volume.
pub fn destroy(reservation_id: &str) {
    if !docker_available() { return; }
    let name = container_name(reservation_id);
    let _ = std::process::Command::new("docker").args(["rm", "-f", &name]).output();
    let _ = std::process::Command::new("docker").args(["volume", "rm", "-f", &volume_name(reservation_id)]).output();
}

pub fn stop_unpaid() {
    if !docker_available() { return; }
    for id in crate::compute_admission::unpaid_now(chrono::Utc::now().timestamp()) {
        let name = container_name(&id);
        if container_running(&name) {
            let _ = std::process::Command::new("docker").args(["rm", "-f", &name]).output();
            eprintln!("[Compute] rental {id} stopped: the next payment has not arrived");
        }
    }
}

/// Remove sandboxes whose reservation is no longer active (terminated, expired,
/// or unknown). Called periodically so cleanup is robust to missed gossip.
pub fn reap_inactive() {
    if !docker_available() { return; }
    let out = match std::process::Command::new("docker")
        .args(["ps", "-a", "--filter", "name=ego-rent-", "--format", "{{.Names}}"])
        .output() {
        Ok(o) if o.status.success() => o,
        _ => return,
    };
    let names = String::from_utf8_lossy(&out.stdout);
    let now = chrono::Utc::now().timestamp();
    for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
        // ego-rent-<reservation_id>  (volumes have the -ws suffix, not listed here)
        let res_id = match name.strip_prefix("ego-rent-") {
            Some(id) => id,
            None => continue,
        };
        let active = crate::compute_admission::is_live(res_id, now)
            && crate::chain_db::get_compute_reservation(res_id).map_or(true, |r| r.status == "active");
        if !active {
            destroy(res_id);
        }
    }
}

#[cfg(test)]
mod netguard_tests {
    use super::*;

    #[test]
    fn the_guard_rejects_every_private_range_and_keeps_loopback() {
        let script = guard_script();
        let lines: Vec<&str> = script.lines().collect();
        let lo = lines.iter().position(|l| *l == "iptables -A OUTPUT -o lo -j ACCEPT").unwrap();
        for net in BLOCKED_V4 {
            let at = lines.iter().position(|l| *l == format!("iptables -A OUTPUT -d {net} -j REJECT")).unwrap();
            assert!(at > lo, "loopback, where the Docker DNS answers, stays open ahead of the block on {net}");
        }
        assert!(script.contains("192.168.0.0/16") && script.contains("10.0.0.0/8") && script.contains("172.16.0.0/12"));
        assert!(script.starts_with("set -e"), "a failed rule stops the guard, so the rental is refused");
        assert!(script.trim_end().ends_with("iptables -S OUTPUT"));
    }

    #[test]
    fn a_rental_starts_only_when_every_block_is_in_place() {
        let mut full = String::from("-P OUTPUT ACCEPT\n-A OUTPUT -o lo -j ACCEPT\n");
        for net in BLOCKED_V4 {
            full.push_str(&format!("-A OUTPUT -d {net} -j REJECT --reject-with icmp-port-unreachable\n"));
        }
        assert!(guard_holds(&full));
        let missing = full.replace("-A OUTPUT -d 192.168.0.0/16 -j REJECT --reject-with icmp-port-unreachable\n", "");
        assert!(!guard_holds(&missing), "a missing home-network block refuses the rental");
        assert!(!guard_holds(""));
    }

    #[test]
    fn the_guard_image_has_the_firewall_tools() {
        assert!(GUARD_DOCKERFILE.contains("iptables") && GUARD_DOCKERFILE.contains("ip6tables"));
        assert!(GUARD_LABEL.ends_with("=1"));
    }
}
