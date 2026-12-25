import React, { useState, useEffect, useRef } from 'react';
import { isMainnet } from '../lib/network';
import { invoke } from '@tauri-apps/api/tauri';
import { open as dialogOpen } from '@tauri-apps/api/dialog';
import { readDir } from '@tauri-apps/api/fs';

interface SiteFile {
  path: string;
  cid: string;
  mime_type: string;
  size: number;
}

interface HostedSite {
  name: string;
  root_cid: string;
  owner: string;
  deployed_at: number;
  updated_at: number;
  file_count: number;
  total_size: number;
  local_url: string;
  files: SiteFile[];
  custom_domain?: string;
}

interface FinalizeFileEntry {
  path: string;
  cid: string;
  mime_type: string;
  size: number;
}

interface FlatFile {
  absolutePath: string;
  relativePath: string;
  name: string;
}

interface HostingPlanOption {
  tier: string;
  label: string;
  usd_per_month: number;
  max_sites: number;
  max_storage_gb: number;
  egoc_per_month: number;
  uegoc_per_month: number;
}

interface HostingChangeInfo {
  switch_now: boolean;
  unused_cents: number;
  cancel_pending: boolean;
}

interface ActiveHostingPlan {
  owner: string;
  tier: string;
  months: number;
  started_at: number;
  expires_at: number;
  paid_uegoc: number;
  tx_hash: string;
}

interface EoNameInfo {
  name: string;
  valid: boolean;
  switched_on: boolean;
  synced: boolean;
  owner: string | null;
  expires_at: number | null;
  mine: boolean;
  available: boolean;
  in_grace: boolean;
  pending: boolean;
  price_per_year_uegoc: number;
  max_years: number;
  url: string;
  confirmed: boolean;
  problem: string | null;
}

interface EoNameRecord {
  name: string;
  owner: string;
  expires_at: number;
  since_height: number;
  tx_hash: string;
}

const EO_NAME = /^[a-z0-9](?:[a-z0-9-]{1,61})[a-z0-9]$/;

interface HostingAccess {
  has_access: boolean;
  in_trial: boolean;
  trial_days_left: number;
  has_plan: boolean;
  plan_tier: string | null;
  plan_expires_at: number | null;
}


async function uploadFolder(
  slug: string,
  folder: string,
  onProgress: (text: string) => void,
): Promise<FinalizeFileEntry[]> {
  const entries = await readDir(folder, { recursive: true });
  const files = flattenDir(entries, folder, folder);
  if (files.length === 0) throw new Error('No files found in selected folder.');
  const finalized: FinalizeFileEntry[] = [];
  let totalSize = 0;
  for (let i = 0; i < files.length; i++) {
    const file = files[i];
    const label = file.name.length > 30 ? '…' + file.name.slice(-27) : file.name;
    onProgress(`Uploading ${i + 1} / ${files.length}: ${label}`);
    const result = await invoke<{ cid: string; size: number }>('deploy_site_file', {
      name: slug,
      file: { path: file.relativePath, source_path: file.absolutePath, mime_type: mimeForFile(file.name) },
    });
    totalSize += result.size;
    if (totalSize > MAX_SITE_SIZE) throw new Error('Total site size exceeds 2 GB.');
    finalized.push({ path: file.relativePath, cid: result.cid, mime_type: mimeForFile(file.name), size: result.size });
  }
  return finalized;
}

type UpdateMode = 'replace' | 'merge';

function UpdateSitePanel({ site, onDone, onClose }: { site: HostedSite; onDone: () => void; onClose: () => void }) {
  const [mode, setMode] = useState<UpdateMode>('merge');
  const [folder, setFolder] = useState<string | null>(null);
  const [picked, setPicked] = useState<FlatFile[]>([]);
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState('');
  const [err, setErr] = useState('');
  const [done, setDone] = useState('');
  const label = site.custom_domain ?? `${site.name}.eo`;

  async function pick() {
    setErr('');
    setDone('');
    try {
      const result = await dialogOpen({ directory: true, recursive: true, multiple: false, title: `Choose the folder for ${label}` });
      if (!result || Array.isArray(result)) return;
      const entries = await readDir(result as string, { recursive: true });
      setFolder(result as string);
      setPicked(flattenDir(entries, result as string, result as string));
    } catch (e) {
      setErr(String(e));
    }
  }

  const existing = new Map(site.files.map(f => [f.path, f]));
  const newPaths = new Set(picked.map(f => f.relativePath));
  const added = picked.filter(f => !existing.has(f.relativePath)).length;
  const changed = picked.length - added;
  const removed = mode === 'replace' ? site.files.filter(f => !newPaths.has(f.path)).length : 0;
  const kept = mode === 'merge' ? site.files.filter(f => !newPaths.has(f.path)).length : 0;
  const keepsIndex = mode === 'merge' ? existing.has('/index.html') || newPaths.has('/index.html') : newPaths.has('/index.html');

  async function update() {
    if (!folder) return;
    setBusy(true);
    setErr('');
    setDone('');
    try {
      setProgress('Preparing…');
      await invoke('deploy_site_begin', { name: site.name, keepKey: mode === 'merge' });
      const uploaded = await uploadFolder(site.name, folder, setProgress);
      const uploadedPaths = new Set(uploaded.map(f => f.path));
      const files = mode === 'merge'
        ? [...site.files.filter(f => !uploadedPaths.has(f.path)), ...uploaded]
        : uploaded;
      setProgress('Publishing the new version…');
      await invoke<HostedSite>('finalize_deploy', { name: site.name, files });
      setDone(`${label} is updated: ${files.length} files. Visitors get the new version within a few minutes.`);
      setFolder(null);
      setPicked([]);
      onDone();
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
      setProgress('');
    }
  }

  const choice = (m: UpdateMode, title: string, text: string) => (
    <button
      onClick={() => setMode(m)}
      disabled={busy}
      className={`flex-1 text-left rounded-xl border p-3 transition-colors ${mode === m ? 'border-lime-400 bg-lime-400/10' : 'border-gray-600 hover:border-gray-500'}`}
    >
      <div className={`text-sm font-semibold ${mode === m ? 'text-lime-300' : 'text-gray-200'}`}>{title}</div>
      <div className="text-xs text-gray-400 mt-0.5">{text}</div>
    </button>
  );

  return (
    <div className="rounded-xl border border-gray-700 bg-gray-900/70 p-4 space-y-3">
      <div className="flex items-center justify-between">
        <div className="text-sm font-semibold">Update {label}</div>
        <button onClick={onClose} disabled={busy} className="text-gray-500 hover:text-white text-lg leading-none">×</button>
      </div>
      <div className="flex gap-2">
        {choice('merge', 'Add or change files', 'Files in the folder are added, or replace the ones with the same path. Everything else stays.')}
        {choice('replace', 'Replace all files', 'The folder becomes the whole site. Files that are not in it are removed.')}
      </div>
      <div className="text-xs text-gray-500">
        The name, domain, database and contract link stay the same. You don't need to remove the site first.
      </div>
      {busy ? (
        <div className="text-sm text-blue-300 animate-pulse">{progress}</div>
      ) : (
        <button onClick={pick} className="w-full border-2 border-dashed border-gray-600 hover:border-lime-400/60 rounded-xl py-4 text-sm text-gray-300 transition-colors">
          {folder ? `${folder.replace(/\\/g, '/').split('/').pop()} · ${picked.length} file${picked.length !== 1 ? 's' : ''} · choose another` : 'Choose the folder'}
        </button>
      )}
      {folder && !busy && (
        <div className="text-xs text-gray-400">
          {added} new · {changed} replaced{mode === 'replace' ? ` · ${removed} removed` : ` · ${kept} kept as they are`}
        </div>
      )}
      {folder && !busy && !keepsIndex && (
        <div className="text-xs text-yellow-300">After this update the site has no index.html, so its home page won't open.</div>
      )}
      {err && <div className="text-xs text-red-400">{err}</div>}
      {done && <div className="text-xs text-green-300">{done}</div>}
      <button
        onClick={update}
        disabled={busy || !folder || picked.length === 0}
        className="w-full py-2.5 bg-lime-600 hover:bg-lime-500 disabled:bg-gray-700 disabled:text-gray-400 rounded-xl text-sm font-semibold transition-colors"
      >
        {busy ? 'Updating…' : `Update ${label}`}
      </button>
    </div>
  );
}

function SiteFileList({ site, onChanged }: { site: HostedSite; onChanged: () => void }) {
  const [confirming, setConfirming] = useState('');
  const [busy, setBusy] = useState('');
  const [err, setErr] = useState('');

  async function remove(path: string) {
    setBusy(path);
    setErr('');
    try {
      await invoke('deploy_site_begin', { name: site.name, keepKey: true });
      await invoke<HostedSite>('finalize_deploy', { name: site.name, files: site.files.filter(f => f.path !== path) });
      onChanged();
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy('');
      setConfirming('');
    }
  }

  return (
    <div className="bg-gray-900 rounded-xl overflow-hidden">
      <div className="max-h-48 overflow-y-auto divide-y divide-gray-700/30">
        {site.files.map(f => (
          <div key={f.path} className="flex items-center justify-between px-3 py-1.5 text-xs gap-3">
            <span className="font-mono text-gray-300 truncate">{f.path}</span>
            <span className="flex items-center gap-2 shrink-0">
              <span className="text-gray-500">{fmtBytes(f.size)}</span>
              {f.path !== '/index.html' && site.files.length > 1 && (
                confirming === f.path ? (
                  <button onClick={() => remove(f.path)} disabled={!!busy} className="text-red-400 hover:text-red-300">
                    {busy === f.path ? 'Removing…' : 'Remove?'}
                  </button>
                ) : (
                  <button onClick={() => setConfirming(f.path)} className="text-gray-500 hover:text-red-400" title="Remove this file from the site">×</button>
                )
              )}
            </span>
          </div>
        ))}
      </div>
      {err && <div className="px-3 py-2 text-xs text-red-400">{err}</div>}
    </div>
  );
}

function slugFromDomain(domain: string): string {
  return domain
    .replace(/^https?:\/\//, '')
    .replace(/^www\./, '')
    .replace(/[^a-z0-9]/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-|-$/g, '');
}

function fmtBytes(b: number): string {
  if (b < 1024) return `${b} B`;
  if (b < 1024 * 1024) return `${(b / 1024).toFixed(1)} KB`;
  if (b < 1024 * 1024 * 1024) return `${(b / 1024 / 1024).toFixed(2)} MB`;
  return `${(b / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function timeAgo(ts: number): string {
  const diff = Math.floor(Date.now() / 1000 - ts);
  if (diff < 60) return 'just now';
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

function mimeForFile(name: string): string {
  const ext = name.split('.').pop()?.toLowerCase() ?? '';
  const map: Record<string, string> = {
    html: 'text/html', htm: 'text/html',
    css: 'text/css', js: 'application/javascript', mjs: 'application/javascript',
    json: 'application/json',
    png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg',
    gif: 'image/gif', svg: 'image/svg+xml', ico: 'image/x-icon', webp: 'image/webp',
    woff: 'font/woff', woff2: 'font/woff2', ttf: 'font/ttf',
    txt: 'text/plain', xml: 'application/xml', pdf: 'application/pdf',
    wasm: 'application/wasm', mp4: 'video/mp4', webm: 'video/webm',
    mp3: 'audio/mpeg', wav: 'audio/wav',
  };
  return map[ext] ?? 'application/octet-stream';
}


const IGNORED_DIRS = new Set([
  'venv', '.venv', 'env', '.env',
  'node_modules', '__pycache__', '.git', '.svn',
  'dist', 'build', '.next', '.nuxt', '.cache',
  'target', '.idea', '.vscode',
]);

function flattenDir(entries: any[], _folderPath: string, base: string): FlatFile[] {
  const normBase = base.replace(/\\/g, '/').replace(/\/+$/, '');
  const result: FlatFile[] = [];
  for (const entry of entries) {
    if (entry.children !== undefined) {
      const dirName = (entry.name ?? '').toLowerCase();
      if (IGNORED_DIRS.has(dirName)) continue;
      result.push(...flattenDir(entry.children, _folderPath, base));
    } else if (entry.path) {
      const normPath = entry.path.replace(/\\/g, '/');
      const rel = normPath.startsWith(normBase)
        ? normPath.slice(normBase.length)
        : '/' + normPath.split('/').pop();
      result.push({
        absolutePath: entry.path,
        relativePath: rel.startsWith('/') ? rel : '/' + rel,
        name: entry.name ?? normPath.split('/').pop() ?? '',
      });
    }
  }
  return result;
}

const MAX_SITE_SIZE = 2 * 1024 * 1024 * 1024;

interface DomainStatus {
  domain: string;
  nameservers: boolean | null;
  certificate: 'none' | 'requested' | 'ready' | 'failed';
  certificate_expires: number | null;
  certificate_error: string | null;
}

interface PublicStatus {
  serving: boolean;
  serving_error: string | null;
  http_port: number;
  https_port: number;
  router: 'unknown' | 'open' | 'failed';
  router_error: string | null;
  public_ip: string | null;
  local_ip: string | null;
  carrier_nat: boolean;
  nameservers: string[];
  domains: DomainStatus[];
}

function Step({ n, state, title, children }: { n: number; state: 'done' | 'wait' | 'error'; title: string; children?: React.ReactNode }) {
  const badge = state === 'done'
    ? 'bg-green-500/15 text-green-300 border-green-500/30'
    : state === 'error'
      ? 'bg-red-500/15 text-red-300 border-red-500/30'
      : 'bg-gray-700/40 text-gray-300 border-gray-600';
  return (
    <div className="flex gap-3">
      <span className={`shrink-0 w-6 h-6 rounded-full border text-xs flex items-center justify-center ${badge}`}>
        {state === 'done' ? '✓' : n}
      </span>
      <div className="flex-1 space-y-1.5">
        <div className="text-sm font-medium text-white">{title}</div>
        {children}
      </div>
    </div>
  );
}

function NsCard({ domain }: { domain: string }) {
  const [status, setStatus] = useState<PublicStatus | null>(null);
  const [copied, setCopied] = useState('');

  useEffect(() => {
    let alive = true;
    const load = () => invoke<PublicStatus>('public_sites_status').then(s => { if (alive) setStatus(s); }).catch(() => {});
    load();
    const id = setInterval(load, 10_000);
    return () => { alive = false; clearInterval(id); };
  }, []);

  function copy(val: string) {
    navigator.clipboard.writeText(val).catch(() => {});
    setCopied(val);
    setTimeout(() => setCopied(''), 2000);
  }

  const d = status?.domains.find(x => x.domain === domain);
  const nsState = d?.nameservers ? 'done' : 'wait';
  const certState = d?.certificate === 'ready' ? 'done' : d?.certificate === 'failed' ? 'error' : 'wait';
  const routerState = status?.carrier_nat ? 'error' : status?.router === 'open' ? 'done' : status?.router === 'failed' ? 'error' : 'wait';
  const nameservers = status?.nameservers ?? ['ns1.egoblockchain.com', 'ns2.egoblockchain.com'];

  return (
    <div className="bg-blue-500/5 border border-blue-500/20 rounded-xl p-4 space-y-4 text-sm">
      <div className="font-semibold text-blue-300">
        Put <span className="font-mono">{domain}</span> online
      </div>

      <Step n={1} state={nsState} title="Point your domain to Ego">
        <div className="text-xs text-gray-400 leading-relaxed">
          Where you bought <span className="text-white font-mono">{domain}</span>, open Nameservers and replace them with:
        </div>
        <div className="space-y-1.5">
          {nameservers.map(ns => (
            <div key={ns} className="bg-gray-900 rounded-lg flex items-center overflow-hidden font-mono text-xs">
              <span className="px-3 py-2 text-green-300 flex-1">{ns}</span>
              <button onClick={() => copy(ns)} className="px-3 py-2 text-gray-400 hover:text-white hover:bg-gray-700 transition-colors border-l border-gray-700">
                {copied === ns ? '✓' : 'Copy'}
              </button>
            </div>
          ))}
        </div>
        <div className="text-xs text-gray-500">
          {d?.nameservers ? 'Your domain now points to Ego.' : 'Not pointing to Ego yet. Changes can take from a few minutes to 48 hours.'}
        </div>
      </Step>

      <Step n={2} state={certState} title="Secure connection (HTTPS)">
        <div className="text-xs text-gray-500 leading-relaxed">
          {d?.certificate === 'ready' && d.certificate_expires
            ? `Certificate from Let's Encrypt, renews automatically before ${new Date(d.certificate_expires * 1000).toLocaleDateString()}.`
            : d?.certificate === 'requested'
              ? "Asking Let's Encrypt for a certificate. This takes a few minutes."
              : d?.certificate === 'failed'
                ? `The certificate could not be issued: ${d.certificate_error ?? 'unknown reason'}. Ego tries again within the hour.`
                : 'Starts on its own once step 1 is done.'}
        </div>
      </Step>

      <Step n={3} state={routerState} title="Let visitors reach this computer">
        <div className="text-xs text-gray-500 leading-relaxed">
          {status?.carrier_nat
            ? 'Your internet provider shares one public address between many customers, so visitors cannot reach this computer. Ask your provider for a public IP address, or host from another connection.'
            : status?.router === 'open'
              ? 'Your router sends website visitors (ports 80 and 443) to this computer.'
              : status?.router === 'failed'
                ? `Your router did not open the ports by itself (${status.router_error}). In your router settings, forward port 80 to ${status.local_ip ?? 'this computer'} port ${status.http_port}, and port 443 to port ${status.https_port}.`
                : 'Checking your router…'}
        </div>
        {status?.serving_error && <div className="text-xs text-red-300">{status.serving_error}</div>}
      </Step>

      <div className="flex items-center justify-between gap-3">
        <div className="text-xs text-gray-500 leading-relaxed">
          This computer serves the site, so it is offline while this computer is off or Ego Desktop is closed.
        </div>
        <button
          onClick={() => invoke('public_sites_refresh').catch(() => {})}
          className="shrink-0 text-xs px-3 py-1.5 rounded-lg bg-gray-800 hover:bg-gray-700 text-gray-300 transition-colors"
        >
          Check again
        </button>
      </div>
    </div>
  );
}

function EoNameCard({ name }: { name: string }) {
  const [info, setInfo] = useState<EoNameInfo | null>(null);
  const [years, setYears] = useState(1);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');

  const refresh = () => {
    invoke<EoNameInfo>('eo_name_info', { name }).then(setInfo).catch(e => setErr(String(e)));
  };

  useEffect(() => {
    refresh();
    const t = setInterval(refresh, 15_000);
    return () => clearInterval(t);
  }, [name]);

  if (!info) return null;
  const price = (info.price_per_year_uegoc * years) / 1_000_000;
  const until = info.expires_at ? new Date(info.expires_at * 1000).toLocaleDateString() : '';

  async function register() {
    setBusy(true);
    setErr('');
    try {
      await invoke<string>('register_eo_name', { name, years });
      refresh();
    } catch (e: any) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  }

  const open = () => invoke('open_in_browser', { url: info.url }).catch(e => setErr(String(e)));

  return (
    <div className="bg-gray-900/60 border border-gray-700 rounded-xl p-4 space-y-3 text-xs">
      <div className="flex items-center justify-between">
        <div className="font-semibold text-sm font-mono">{name}.eo</div>
        <button onClick={open} className="px-2.5 py-1.5 bg-gray-700 hover:bg-gray-600 rounded-lg">Open</button>
      </div>
      {!info.valid ? (
        <div className="text-gray-400">This site name can't be a .eo name. Use 3 to 63 lowercase letters, digits or hyphens.</div>
      ) : !info.switched_on ? (
        <div className="text-gray-400">
          .eo names switch on with a coming release. Until then this site opens on this computer only.
        </div>
      ) : !info.confirmed ? (
        <div className="text-yellow-300">{info.problem ?? 'Could not confirm this name with other computers yet.'}</div>
      ) : info.pending ? (
        <div className="text-yellow-300">Waiting for a block to confirm {name}.eo…</div>
      ) : info.mine && !info.in_grace ? (
        <div className="text-green-300">
          {name}.eo is yours until {until}. Anyone with Ego Desktop can open it, also while this computer is off if you have a hosting plan.
        </div>
      ) : info.available || info.mine ? (
        <div className="text-gray-300">
          {info.in_grace
            ? `${name}.eo expired on ${until}. Renew it before someone else can take it.`
            : `${name}.eo is free. Register it on the Ego chain so anyone with Ego Desktop can open this site.`}
        </div>
      ) : (
        <div className="text-red-300">
          {name}.eo belongs to {info.owner?.slice(0, 14)}… until {until}. Publish under another name.
        </div>
      )}
      {info.switched_on && info.valid && !info.pending && (info.available || info.mine) && (
        <div className="flex items-center gap-2">
          <select
            value={years}
            onChange={e => setYears(Number(e.target.value))}
            className="bg-gray-800 border border-gray-600 rounded-lg px-2 py-1.5"
          >
            {[1, 2, 3, 5, 10].filter(y => y <= info.max_years).map(y => (
              <option key={y} value={y}>{y} year{y > 1 ? 's' : ''}</option>
            ))}
          </select>
          <button
            onClick={register}
            disabled={busy || !info.synced}
            className="flex-1 py-1.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 rounded-lg font-semibold"
          >
            {busy ? 'Sending…' : `${info.mine ? 'Renew' : 'Register'} for ${price.toFixed(2)} EGOC`}
          </button>
        </div>
      )}
      {info.switched_on && !info.synced && <div className="text-gray-500">Still reading .eo names from the chain…</div>}
      {err && <div className="text-red-400">{err}</div>}
    </div>
  );
}

function RemoveModal({ site, onConfirm, onCancel }: {
  site: HostedSite;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const label = site.custom_domain ?? site.name;
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center p-4" onClick={onCancel}>
      <div className="absolute inset-0 bg-black/60 backdrop-blur-sm" />
      <div
        className="relative w-full max-w-sm bg-gray-800 border border-gray-700 rounded-2xl shadow-2xl p-6 space-y-5"
        onClick={e => e.stopPropagation()}
      >
        <div className="flex items-start gap-4">
          <div className="w-10 h-10 rounded-xl bg-red-500/15 border border-red-500/30 flex items-center justify-center shrink-0">
            <svg className="w-5 h-5 text-red-400" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={2}>
              <path strokeLinecap="round" strokeLinejoin="round" d="M19 7l-.867 12.142A2 2 0 0116.138 21H7.862a2 2 0 01-1.995-1.858L5 7m5 4v6m4-6v6m1-10V4a1 1 0 00-1-1h-4a1 1 0 00-1 1v3M4 7h16" />
            </svg>
          </div>
          <div>
            <div className="font-semibold text-white">Remove site</div>
            <div className="text-sm text-gray-400 mt-1">
              This will permanently remove <span className="text-white font-mono">{label}</span> and all its files from the network.
            </div>
          </div>
        </div>

        <div className="bg-gray-900 rounded-xl px-4 py-3 text-xs text-gray-500 space-y-1">
          <div className="flex justify-between">
            <span>Files</span>
            <span className="text-gray-300">{site.file_count}</span>
          </div>
          <div className="flex justify-between">
            <span>Size</span>
            <span className="text-gray-300">{fmtBytes(site.total_size)}</span>
          </div>
          {site.custom_domain && (
            <div className="flex justify-between">
              <span>Domain</span>
              <span className="text-gray-300 font-mono">{site.custom_domain}</span>
            </div>
          )}
        </div>

        <div className="flex gap-3">
          <button
            onClick={onCancel}
            className="flex-1 py-2.5 bg-gray-700 hover:bg-gray-600 rounded-xl text-sm font-medium transition-colors"
          >
            Cancel
          </button>
          <button
            onClick={onConfirm}
            className="flex-1 py-2.5 bg-red-600 hover:bg-red-500 rounded-xl text-sm font-semibold transition-colors"
          >
            Remove
          </button>
        </div>
      </div>
    </div>
  );
}

interface DbUsage {
  has_database: boolean;
  used_bytes: number;
  allowed_bytes: number;
  hosting_bytes: number;
  storage_bytes: number;
  keepers: number;
  limits: { records_per_collection: number; site_writes_per_minute: number; author_writes_per_minute: number };
}

function DbLine({ name }: { name: string }) {
  const [u, setU] = useState<DbUsage | null>(null);

  useEffect(() => {
    invoke<DbUsage>('eo_db_usage', { name }).then(setU).catch(() => {});
  }, [name]);

  if (!u || !u.has_database) return null;
  const source = u.hosting_bytes && u.storage_bytes
    ? 'your hosting and storage plans'
    : u.hosting_bytes
      ? 'your hosting plan'
      : u.storage_bytes
        ? 'your storage plan'
        : '';
  const pct = u.allowed_bytes > 0 ? Math.min(100, (u.used_bytes / u.allowed_bytes) * 100) : 0;
  const title = source
    ? `Room comes from ${source}. Up to ${u.limits.records_per_collection.toLocaleString()} records per collection.`
    : 'Free: 100 MB on this computer only. A hosting or storage plan adds its space, faster limits and 3 more computers that keep it.';
  return (
    <div className="flex items-center gap-2 text-[11px] text-gray-400" title={title}>
      <span className="text-gray-500">Database</span>
      <div className="h-1.5 w-20 rounded-full bg-gray-700 overflow-hidden">
        <div className={`h-full rounded-full ${pct > 90 ? 'bg-red-400' : 'bg-lime-400'}`} style={{ width: `${Math.max(pct, 2)}%` }} />
      </div>
      <span>{fmtBytes(u.used_bytes)} of {fmtBytes(u.allowed_bytes)}</span>
      <span className="text-gray-600">·</span>
      <span>{source ? `uses free space in ${source}, no extra cost` : 'free, this computer only'}</span>
      <span className="text-gray-600">·</span>
      <span>on {u.keepers} computer{u.keepers !== 1 ? 's' : ''}</span>
    </div>
  );
}

interface CopyHolder {
  address: string;
  plan: boolean;
  state: 'full' | 'partial' | 'older' | 'missing' | 'no_answer';
  have: number;
  total: number;
}

interface SiteCopies {
  files: number;
  plan_active: boolean;
  full: number;
  holders: CopyHolder[];
  checked_at: number;
}

function CopiesLine({ name, updatedAt }: { name: string; updatedAt: number }) {
  const [c, setC] = useState<SiteCopies | null>(null);
  const [busy, setBusy] = useState(true);
  const [err, setErr] = useState('');
  const [open, setOpen] = useState(false);
  const run = useRef(0);

  function check(refresh: boolean) {
    const mine = ++run.current;
    setBusy(true);
    setErr('');
    invoke<SiteCopies>('site_copies', { name, refresh })
      .then(r => { if (run.current === mine) setC(r); })
      .catch(e => { if (run.current === mine) setErr(String(e)); })
      .finally(() => { if (run.current === mine) setBusy(false); });
  }

  useEffect(() => {
    check(false);
    return () => { run.current++; };
  }, [name, updatedAt]);

  const hosts = c ? c.holders.filter(h => h.plan) : [];
  const hostsFull = hosts.filter(h => h.state === 'full').length;
  const visitors = c ? c.holders.length - hosts.length : 0;
  const text = !c
    ? err || 'checking other computers…'
    : c.plan_active
      ? hosts.length
        ? `${hostsFull} of ${hosts.length} plan computers have all ${c.files} files`
        : 'your plan has no computers assigned yet'
      : c.full
        ? `${c.full} visitor${c.full !== 1 ? 's have' : ' has'} all ${c.files} files, no hosting plan`
        : 'only this computer has the whole site';
  const tone = !c ? 'text-gray-500' : c.full ? 'text-green-300' : 'text-yellow-300';
  const describe = (h: CopyHolder) =>
    h.state === 'full' ? 'all files'
      : h.state === 'partial' ? `${h.have} of ${h.total} files`
        : h.state === 'older' ? 'has an older version'
          : h.state === 'missing' ? 'no files yet'
            : 'no answer: offline or an older app';

  return (
    <div className="text-[11px] text-gray-400 space-y-1">
      <div className="flex items-center gap-2 flex-wrap">
        <span className="text-gray-500">Copies</span>
        <span className={tone}>{text}</span>
        {c && c.plan_active && visitors > 0 && <span className="text-gray-500">+ {visitors} visitor{visitors !== 1 ? 's' : ''}</span>}
        {c && c.holders.length > 0 && (
          <button onClick={() => setOpen(!open)} className="text-gray-400 hover:text-white">{open ? 'Hide' : 'Details'}</button>
        )}
        <button onClick={() => check(true)} disabled={busy} className="text-gray-400 hover:text-white disabled:text-gray-600">
          {busy ? 'Checking…' : 'Check again'}
        </button>
      </div>
      {c && err && <div className="text-red-400">{err}</div>}
      {c && !c.full && (
        <div className="text-gray-500">
          {c.plan_active
            ? 'Keep Ego Desktop open until a plan computer has every file.'
            : 'It may not open while this computer is off. A hosting plan keeps full copies on other computers.'}
        </div>
      )}
      {open && c && c.holders.map(h => (
        <div key={h.address} className="flex items-center gap-2">
          <span className="font-mono text-gray-500">{h.address.slice(0, 10)}…{h.address.slice(-6)}</span>
          <span className="text-gray-600">{h.plan ? 'plan' : 'visitor'}</span>
          <span className={h.state === 'full' ? 'text-green-300' : 'text-yellow-300'}>{describe(h)}</span>
        </div>
      ))}
    </div>
  );
}

function useMyEoNames() {
  const [names, setNames] = useState<EoNameRecord[] | null>(null);
  const [err, setErr] = useState('');

  const refresh = () => {
    invoke<EoNameRecord[]>('my_eo_names')
      .then(list => {
        setNames([...list].sort((a, b) => a.name.localeCompare(b.name)));
        setErr('');
      })
      .catch(e => setErr(String(e)));
  };

  useEffect(() => {
    refresh();
    const t = setInterval(refresh, 20_000);
    return () => clearInterval(t);
  }, []);

  return { names, err, refresh };
}

function MoreMenu({ items }: { items: { label: string; onClick: () => void; danger?: boolean }[] }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener('mousedown', close);
    return () => document.removeEventListener('mousedown', close);
  }, [open]);

  return (
    <div ref={ref} className="relative">
      <button
        onClick={() => setOpen(!open)}
        title="More"
        className={`w-8 h-8 rounded-lg flex items-center justify-center transition-colors ${open ? 'bg-gray-700 text-white' : 'text-gray-400 hover:text-white hover:bg-gray-700'}`}
      >
        <svg className="w-4 h-4" viewBox="0 0 20 20" fill="currentColor">
          <circle cx="4" cy="10" r="1.6" />
          <circle cx="10" cy="10" r="1.6" />
          <circle cx="16" cy="10" r="1.6" />
        </svg>
      </button>
      {open && (
        <div className="absolute right-0 top-10 z-30 w-48 rounded-xl border border-gray-700 bg-gray-900 shadow-2xl py-1.5">
          {items.map(i => (
            <button
              key={i.label}
              onClick={() => {
                setOpen(false);
                i.onClick();
              }}
              className={`w-full text-left px-3.5 py-2 text-xs transition-colors hover:bg-gray-800 ${i.danger ? 'text-red-400' : 'text-gray-200'}`}
            >
              {i.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

type Panel = 'update' | 'files' | 'name' | 'domain' | null;
type Focus = { name: string; panel: Panel; at: number } | null;

function Pill({ tone, children }: { tone: 'green' | 'yellow' | 'gray' | 'red'; children: React.ReactNode }) {
  const tones = {
    green: 'text-green-300 bg-green-400/10 border-green-400/25',
    yellow: 'text-yellow-300 bg-yellow-400/10 border-yellow-400/25',
    gray: 'text-gray-400 bg-gray-700/40 border-gray-600',
    red: 'text-red-300 bg-red-400/10 border-red-400/25',
  };
  const dots = { green: 'bg-green-400', yellow: 'bg-yellow-400', gray: 'bg-gray-500', red: 'bg-red-400' };
  return (
    <span className={`shrink-0 inline-flex items-center gap-1.5 text-[11px] font-medium border rounded-full px-2 py-0.5 ${tones[tone]}`}>
      <span className={`w-1.5 h-1.5 rounded-full ${dots[tone]}`} />
      {children}
    </span>
  );
}

function SiteCard({ site, record, dns, focus, onChanged, onPublish, onPreview, onRemove }: {
  site: HostedSite | null;
  record: EoNameRecord | null;
  dns?: 'pending' | 'live' | 'checking';
  focus: Focus;
  onChanged: () => void;
  onPublish: (name: string) => void;
  onPreview: (site: HostedSite) => void;
  onRemove: (site: HostedSite) => void;
}) {
  const [panel, setPanel] = useState<Panel>(null);
  const [copied, setCopied] = useState(false);
  const [err, setErr] = useState('');
  const box = useRef<HTMLDivElement>(null);
  const name = site ? site.name : record ? record.name : '';
  const custom = site?.custom_domain;
  const address = custom ?? `${name}.eo`;
  const now = Date.now() / 1000;
  const days = record ? Math.floor((record.expires_at - now) / 86_400) : null;
  const until = record ? new Date(record.expires_at * 1000).toLocaleDateString() : '';

  useEffect(() => {
    if (focus && focus.name === name) {
      setPanel(focus.panel);
      setTimeout(() => box.current?.scrollIntoView({ behavior: 'smooth', block: 'center' }), 60);
    }
  }, [focus, name]);

  const toggle = (p: Panel) => setPanel(panel === p ? null : p);
  const open = () => invoke('open_ego_browser', { address }).catch(e => setErr(String(e)));
  const copy = () => {
    navigator.clipboard.writeText(custom ? `https://${custom}` : address).catch(() => {});
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };

  const pill = !site
    ? <Pill tone="gray">No site yet</Pill>
    : custom
      ? dns === 'live' ? <Pill tone="green">Live</Pill> : <Pill tone="yellow">Waiting for DNS</Pill>
      : record
        ? days !== null && days < 0 ? <Pill tone="red">Name expired</Pill> : <Pill tone="green">Live</Pill>
        : <Pill tone="yellow">This computer only</Pill>;

  const nameLine = record ? (
    <span className={days !== null && days < 0 ? 'text-red-300' : days !== null && days < 30 ? 'text-yellow-300' : 'text-gray-500'}>
      {days !== null && days < 0
        ? `Name expired on ${until}. Renew it now.`
        : days !== null && days < 30
          ? `Name expires in ${days} day${days !== 1 ? 's' : ''}`
          : `Name yours until ${until}`}
    </span>
  ) : site && !custom ? (
    <button onClick={() => setPanel('name')} className="text-yellow-300 hover:text-yellow-200 underline-offset-2 hover:underline">
      Register {name}.eo so everyone can open it
    </button>
  ) : null;

  const menu: { label: string; onClick: () => void; danger?: boolean }[] = [];
  if (site) {
    menu.push({ label: copied ? 'Copied' : 'Copy address', onClick: copy });
    menu.push({ label: 'Preview here', onClick: () => onPreview(site) });
    menu.push({ label: 'Files', onClick: () => toggle('files') });
    if (!custom) menu.push({ label: record ? 'Renew name' : 'Register name', onClick: () => toggle('name') });
    if (custom) menu.push({ label: 'Domain setup', onClick: () => toggle('domain') });
    menu.push({ label: 'Remove site', onClick: () => onRemove(site), danger: true });
  }

  return (
    <div ref={box} id={`site-${name}`} className={`bg-gray-800 border rounded-2xl transition-colors ${panel ? 'border-gray-600' : 'border-gray-700'}`}>
      <div className="p-4 flex items-start gap-4">
        <div className={`w-11 h-11 rounded-xl flex items-center justify-center text-base font-bold shrink-0 ${site ? (custom ? 'bg-gradient-to-br from-blue-500 to-cyan-600 text-white' : 'bg-gradient-to-br from-lime-300 to-emerald-600 text-gray-950') : 'bg-gray-700 text-gray-400'}`}>
          {address.charAt(0).toUpperCase()}
        </div>
        <div className="flex-1 min-w-0 space-y-1">
          <div className="flex items-center gap-2 min-w-0">
            <span className="font-mono font-semibold text-[15px] truncate">{address}</span>
            {pill}
          </div>
          <div className="text-xs text-gray-400">
            {site
              ? `${site.file_count} file${site.file_count !== 1 ? 's' : ''} · ${fmtBytes(site.total_size)} · updated ${timeAgo(site.updated_at)}`
              : 'Registered on the Ego chain. Nothing published on it yet.'}
          </div>
          {nameLine && <div className="text-xs">{nameLine}</div>}
          {site && !custom && <DbLine name={name} />}
          {site && (custom || record) && <CopiesLine name={name} updatedAt={site.updated_at} />}
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          {site ? (
            <>
              <button
                onClick={() => (custom ? onPreview(site) : open())}
                className="px-3 py-1.5 bg-gray-700 hover:bg-gray-600 rounded-lg text-xs font-medium transition-colors"
              >
                Open
              </button>
              <button
                onClick={() => toggle('update')}
                className={`px-3 py-1.5 rounded-lg text-xs font-semibold transition-colors ${panel === 'update' ? 'bg-lime-400 text-gray-950' : 'bg-lime-500/15 hover:bg-lime-500/25 text-lime-300'}`}
              >
                Update
              </button>
              <MoreMenu items={menu} />
            </>
          ) : (
            <>
              <button
                onClick={() => onPublish(name)}
                className="px-3 py-1.5 bg-blue-600 hover:bg-blue-500 rounded-lg text-xs font-semibold transition-colors"
              >
                Publish a site
              </button>
              <button
                onClick={() => toggle('name')}
                className={`px-3 py-1.5 rounded-lg text-xs font-medium transition-colors ${panel === 'name' ? 'bg-gray-600' : 'bg-gray-700 hover:bg-gray-600'}`}
              >
                Renew
              </button>
            </>
          )}
        </div>
      </div>

      {panel && (
        <div className="px-4 pb-4">
          {panel === 'update' && site && <UpdateSitePanel site={site} onDone={onChanged} onClose={() => setPanel(null)} />}
          {panel === 'files' && site && (
            <div className="space-y-2">
              <div className="flex items-center justify-between text-xs">
                <span className="font-medium text-gray-300">Files of {address}</span>
                <button onClick={() => setPanel(null)} className="text-gray-500 hover:text-white">Close</button>
              </div>
              <SiteFileList site={site} onChanged={onChanged} />
            </div>
          )}
          {panel === 'name' && <EoNameCard name={name} />}
          {panel === 'domain' && custom && <NsCard domain={custom} />}
        </div>
      )}
      {err && <div className="px-4 pb-3 text-xs text-red-400">{err}</div>}
    </div>
  );
}

function BrowserBar() {
  const [input, setInput] = useState('');
  const [share, setShare] = useState(true);
  const [err, setErr] = useState('');

  useEffect(() => {
    invoke<boolean>('eo_sharing').then(setShare).catch(() => {});
  }, []);

  const host = input.trim().toLowerCase().replace(/^https?:\/\//, '').replace(/[\/?#].*$/, '');
  const name = host.replace(/^www\./, '').replace(/\.eo$/, '');
  const isEo = host.endsWith('.eo') && EO_NAME.test(name);
  const ok = input.trim().length > 0;

  async function visit() {
    if (!ok) return;
    setErr('');
    try {
      await invoke('open_ego_browser', { address: input.trim() });
    } catch (e: any) {
      setErr(String(e));
    }
  }

  async function visitOutside() {
    setErr('');
    try {
      const url = await invoke<string>('eo_site_url', { name });
      await invoke('open_in_browser', { url });
    } catch (e: any) {
      setErr(String(e));
    }
  }

  async function toggleShare(on: boolean) {
    setShare(on);
    try {
      await invoke('set_eo_sharing', { on });
    } catch (e: any) {
      setErr(String(e));
      setShare(!on);
    }
  }

  return (
    <div className="bg-gray-800/70 border border-gray-700 rounded-2xl p-3 space-y-2">
      <div className="flex items-center gap-2">
        <div className="flex-1 flex items-center gap-2.5 bg-gray-900 border border-gray-700 focus-within:border-blue-500 rounded-xl px-3 transition-colors">
          <svg className="w-4 h-4 text-gray-500 shrink-0" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.8}>
            <circle cx="12" cy="12" r="9" />
            <path strokeLinecap="round" d="M3 12h18M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3z" />
          </svg>
          <input
            value={input}
            onChange={e => setInput(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') visit(); }}
            placeholder="Open a .eo site, a web address or a search"
            className="flex-1 bg-transparent py-2.5 text-sm outline-none font-mono min-w-0"
          />
        </div>
        <button
          onClick={visit}
          disabled={!ok}
          className="px-4 py-2.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 rounded-xl text-sm font-semibold transition-colors whitespace-nowrap"
        >
          Open in Ego Browser
        </button>
      </div>
      <div className="flex items-center justify-between gap-3 px-1 text-[11px] text-gray-500">
        <label
          className="flex items-center gap-2 cursor-pointer hover:text-gray-300"
          title="Other computers can fetch the .eo sites you open from this one, and the network can see that this computer has them."
        >
          <input type="checkbox" checked={share} onChange={e => toggleShare(e.target.checked)} />
          Help serve the .eo sites I open
        </label>
        {isEo && (
          <button onClick={visitOutside} className="hover:text-white underline-offset-2 hover:underline">
            Open {name}.eo in my own browser instead
          </button>
        )}
      </div>
      {err && <div className="px-1 text-xs text-red-400">{err}</div>}
    </div>
  );
}

function StepTitle({ n, title, done }: { n: number; title: string; done: boolean }) {
  return (
    <div className="flex items-center gap-2.5">
      <span className={`w-6 h-6 rounded-full text-xs font-bold flex items-center justify-center ${done ? 'bg-lime-400 text-gray-950' : 'bg-gray-700 text-gray-300'}`}>
        {done ? '✓' : n}
      </span>
      <span className="text-sm font-semibold">{title}</span>
    </div>
  );
}

type TabKey = 'sites' | 'publish' | 'plan';

const HostingPage: React.FC = () => {
  const [tab, setTab]             = useState<TabKey>('sites');
  const [sites, setSites]         = useState<HostedSite[]>([]);
  const [loading, setLoading]     = useState(true);
  const [deploying, setDeploying] = useState(false);
  const [deployProgress, setDeployProgress] = useState('');
  const [error, setError]         = useState('');
  const [mode, setMode]           = useState<'eo' | 'domain'>('eo');
  const [nameInput, setNameInput] = useState('');
  const [domainText, setDomainText] = useState('');
  const [selectedFolder, setSelectedFolder] = useState<string | null>(null);
  const [folderName, setFolderName]         = useState('');
  const [folderFileCount, setFolderFileCount] = useState(0);
  const [justDeployed, setJustDeployed] = useState<{ domain: string; name: string } | null>(null);
  const [removingSite, setRemovingSite] = useState<HostedSite | null>(null);
  const [dnsStatuses, setDnsStatuses] = useState<Record<string, 'pending' | 'live' | 'checking'>>({});
  const [plans, setPlans]             = useState<HostingPlanOption[]>([]);
  const [myPlan, setMyPlan]           = useState<ActiveHostingPlan | null>(null);
  const [planMonths, setPlanMonths]   = useState(1);
  const [purchasing, setPurchasing]   = useState('');
  const [planError, setPlanError]     = useState('');
  const [planNotice, setPlanNotice]   = useState('');
  const [change, setChange]           = useState<HostingChangeInfo | null>(null);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [cancelling, setCancelling]   = useState(false);
  const [access, setAccess]           = useState<HostingAccess | null>(null);
  const [previewSite, setPreviewSite] = useState<HostedSite | null>(null);
  const [previewInput, setPreviewInput] = useState('');
  const [focus, setFocus]             = useState<Focus>(null);
  const { names, err: namesErr, refresh: refreshNames } = useMyEoNames();

  const load = () => {
    invoke<HostedSite[]>('get_hosted_sites')
      .then(setSites).catch(() => {}).finally(() => setLoading(false));
  };

  const checkDnsStatuses = useRef<(sitesArr: HostedSite[]) => void>();
  checkDnsStatuses.current = (sitesArr: HostedSite[]) => {
    sitesArr.forEach(site => {
      if (!site.custom_domain) return;
      const d = site.custom_domain;
      setDnsStatuses(prev => ({ ...prev, [d]: prev[d] ?? 'checking' }));
      invoke<string>('check_domain_status', { domain: d })
        .then(status => setDnsStatuses(prev => ({ ...prev, [d]: status as 'pending' | 'live' })))
        .catch(() => setDnsStatuses(prev => ({ ...prev, [d]: 'pending' })));
    });
  };

  useEffect(() => {
    load();
    invoke<HostingPlanOption[]>('get_hosting_plans').then(setPlans).catch(() => {});
    invoke<ActiveHostingPlan | null>('get_my_hosting_plan').then(setMyPlan).catch(() => {});
    invoke<HostingAccess>('get_hosting_access').then(setAccess).catch(() => {});
    invoke<HostingChangeInfo>('hosting_change_info').then(setChange).catch(() => {});
  }, []);

  useEffect(() => {
    if (sites.length > 0) checkDnsStatuses.current!(sites);
    const interval = setInterval(() => {
      if (sites.length > 0) checkDnsStatuses.current!(sites);
    }, 60_000);
    return () => clearInterval(interval);
  }, [sites]);

  const publishTo = (name: string) => {
    setMode('eo');
    setNameInput(name);
    setTab('publish');
  };

  const openPanel = (name: string, panel: Panel) => {
    setTab('sites');
    setFocus({ name, panel, at: Date.now() });
  };

  async function pickFolder() {
    try {
      const result = await dialogOpen({ directory: true, recursive: true, multiple: false, title: 'Select website folder' });
      if (!result || Array.isArray(result)) return;
      const folder = result as string;
      setSelectedFolder(folder);
      setFolderName(folder.replace(/\\/g, '/').split('/').pop() || folder);
      setError('');
      const entries = await readDir(folder, { recursive: true });
      const files = flattenDir(entries, folder, folder);
      setFolderFileCount(files.length);
    } catch (e: any) {
      setError(String(e));
    }
  }

  const domain = mode === 'eo'
    ? (nameInput ? `${nameInput}.eo` : '')
    : domainText.trim().toLowerCase().replace(/^https?:\/\//, '').replace(/\/$/, '');
  const isEo = domain.endsWith('.eo');
  const eoName = isEo ? domain.slice(0, -3) : '';
  const isValidDomain = isEo ? EO_NAME.test(eoName) : domain.length >= 3 && domain.includes('.');
  const slug = isEo ? eoName : isValidDomain ? slugFromDomain(domain) : '';
  const accessOk  = !access || access.has_access;
  const canDeploy = !deploying && isValidDomain && selectedFolder !== null && accessOk;
  const ownsName  = isEo && !!names?.some(n => n.name === eoName);
  const existing  = isValidDomain ? sites.find(s => s.name === slug) : undefined;
  const freeNames = (names ?? []).filter(n => !sites.some(s => s.name === n.name && !s.custom_domain));

  async function deploy() {
    if (!canDeploy || !selectedFolder) return;
    setDeploying(true);
    setError('');

    try {
      setDeployProgress('Preparing…');
      await invoke('deploy_site_begin', { name: slug });
      const finalized = await uploadFolder(slug, selectedFolder, setDeployProgress);

      setDeployProgress('Publishing to the network…');
      await invoke<HostedSite>('finalize_deploy', { name: slug, files: finalized });
      if (!isEo) await invoke('set_custom_domain', { name: slug, domain });

      setJustDeployed({ domain, name: slug });
      setNameInput('');
      setDomainText('');
      setSelectedFolder(null);
      setFolderName('');
      setFolderFileCount(0);
      load();
      refreshNames();
      setTab('sites');
    } catch (e: any) {
      setError(String(e));
    } finally {
      setDeploying(false);
      setDeployProgress('');
    }
  }

  async function confirmUndeploy() {
    if (!removingSite) return;
    const site = removingSite;
    setRemovingSite(null);
    try {
      await invoke('undeploy_site', { name: site.name });
      if (justDeployed?.name === site.name) setJustDeployed(null);
      load();
    } catch (e: any) {
      setError(String(e));
    }
  }

  const refreshPlan = () => {
    invoke<ActiveHostingPlan | null>('get_my_hosting_plan').then(setMyPlan).catch(() => {});
    invoke<HostingPlanOption[]>('get_hosting_plans').then(setPlans).catch(() => {});
    invoke<HostingAccess>('get_hosting_access').then(setAccess).catch(() => {});
    invoke<HostingChangeInfo>('hosting_change_info').then(setChange).catch(() => {});
  };

  async function cancelPlan() {
    setCancelling(true);
    setPlanError('');
    setPlanNotice('');
    try {
      const cents = await invoke<number>('cancel_hosting_plan');
      setConfirmCancel(false);
      if (change?.switch_now) {
        setPlanNotice(`Cancellation sent. When it is in a block the plan ends and $${(cents / 100).toFixed(2)} of unused time comes back to you as EGUSD.`);
      } else {
        setMyPlan(null);
      }
      refreshPlan();
      setTimeout(refreshPlan, 15_000);
    } catch (e: any) {
      setPlanError(String(e));
    } finally {
      setCancelling(false);
    }
  }

  async function buyPlan(tier: string) {
    setPurchasing(tier);
    setPlanError('');
    setPlanNotice('');
    try {
      const plan = await invoke<ActiveHostingPlan>('purchase_hosting_plan', { tier, months: planMonths, payWithEgusd: true });
      const label = plans.find(p => p.tier === plan.tier)?.label ?? plan.tier;
      const startsLater = plan.started_at > Date.now() / 1000 + 60;
      if (startsLater) {
        setPlanNotice(`${label} plan paid for ${plan.months} month${plan.months !== 1 ? 's' : ''}. It starts on ${new Date(plan.started_at * 1000).toLocaleDateString()}, when your current plan ends, and runs until ${new Date(plan.expires_at * 1000).toLocaleDateString()}.`);
      } else {
        setMyPlan(plan);
        setPlanNotice(`${label} plan paid. It is active until ${new Date(plan.expires_at * 1000).toLocaleDateString()}.`);
      }
      refreshPlan();
      setTimeout(refreshPlan, 15_000);
    } catch (e: any) {
      setPlanError(String(e));
    } finally {
      setPurchasing('');
    }
  }

  const entries: { key: string; site: HostedSite | null; record: EoNameRecord | null }[] = [
    ...[...sites]
      .sort((a, b) => b.updated_at - a.updated_at)
      .map(s => ({ key: `s-${s.name}`, site: s, record: s.custom_domain ? null : names?.find(n => n.name === s.name) ?? null })),
    ...freeNames.map(n => ({ key: `n-${n.name}`, site: null, record: n })),
  ];

  const activePlan = plans.find(p => p.tier === myPlan?.tier);
  const planChip = myPlan ? (
    <button onClick={() => setTab('plan')} className="shrink-0 inline-flex items-center gap-2 text-xs font-medium text-green-300 bg-green-500/10 border border-green-500/25 hover:border-green-500/50 rounded-full px-3 py-1.5 transition-colors">
      <span className="w-1.5 h-1.5 rounded-full bg-green-400" />
      <span><span className="capitalize">{activePlan?.label ?? myPlan.tier}</span> plan · until {new Date(myPlan.expires_at * 1000).toLocaleDateString()}</span>
    </button>
  ) : access && !access.has_access ? (
    <button onClick={() => setTab('plan')} className="shrink-0 text-xs font-medium text-red-300 bg-red-500/10 border border-red-500/30 rounded-full px-3 py-1.5">
      Trial ended · choose a plan
    </button>
  ) : access && access.in_trial ? (
    <button onClick={() => setTab('plan')} className="shrink-0 text-xs font-medium text-yellow-300 bg-yellow-500/10 border border-yellow-500/30 rounded-full px-3 py-1.5">
      Free trial · {access.trial_days_left} day{access.trial_days_left !== 1 ? 's' : ''} left
    </button>
  ) : null;

  const tabs: { key: TabKey; label: string; count?: number }[] = [
    { key: 'sites', label: 'My sites', count: entries.length },
    { key: 'publish', label: 'Publish' },
    { key: 'plan', label: 'Plan' },
  ];

  return (
    <div className="p-6 space-y-5 max-w-3xl mx-auto">

      {removingSite && (
        <RemoveModal
          site={removingSite}
          onConfirm={confirmUndeploy}
          onCancel={() => setRemovingSite(null)}
        />
      )}

      <div className="flex items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-bold flex items-center gap-2">
            Web Hosting
            <span className="text-[11px] font-semibold text-yellow-300 bg-yellow-500/10 border border-yellow-500/30 rounded-full px-2 py-0.5">{isMainnet() ? 'Beta' : 'Testnet'}</span>
          </h2>
          <p className="text-sm text-gray-400 mt-1">
            Publish websites on the Ego network with a .eo name or your own domain.
          </p>
        </div>
        {planChip}
      </div>

      <div className="bg-yellow-500/10 border border-yellow-500/30 rounded-xl px-4 py-3 text-xs text-yellow-200/90">
        {isMainnet() ? 'Hosting is new and still being tested.' : 'Hosting runs on the Ego testnet and is still being tested.'} Keep your own copy of every site you publish here.
      </div>

      <BrowserBar />

      <div className="flex gap-1 bg-gray-800/60 border border-gray-700 rounded-xl p-1">
        {tabs.map(t => (
          <button
            key={t.key}
            onClick={() => setTab(t.key)}
            className={`flex-1 py-2 rounded-lg text-sm font-medium transition-colors ${tab === t.key ? 'bg-gray-700 text-white shadow' : 'text-gray-400 hover:text-white'}`}
          >
            {t.label}
            {t.count !== undefined && t.count > 0 && (
              <span className={`ml-2 text-[11px] px-1.5 py-0.5 rounded-md ${tab === t.key ? 'bg-gray-600 text-gray-200' : 'bg-gray-700/60 text-gray-400'}`}>{t.count}</span>
            )}
          </button>
        ))}
      </div>

      {tab === 'sites' && (
        <div className="space-y-3">
          {justDeployed && (
            <div className="bg-green-500/10 border border-green-500/30 rounded-2xl p-4 space-y-3">
              <div className="flex items-center justify-between">
                <div className="font-semibold text-green-300 text-sm">{justDeployed.domain} is published on the Ego network</div>
                <button onClick={() => setJustDeployed(null)} className="text-gray-500 hover:text-white text-xl leading-none">×</button>
              </div>
              {justDeployed.domain.endsWith('.eo')
                ? <EoNameCard name={justDeployed.name} />
                : <NsCard domain={justDeployed.domain} />}
            </div>
          )}

          {error && <div className="text-sm text-red-400 bg-red-500/10 rounded-xl px-4 py-2.5">{error}</div>}

          {loading || names === null ? (
            <div className="bg-gray-800 border border-gray-700 rounded-2xl px-5 py-10 text-center text-sm text-gray-500 animate-pulse">
              Loading your sites…
            </div>
          ) : entries.length === 0 ? (
            <div className="bg-gray-800 border border-dashed border-gray-600 rounded-2xl px-6 py-12 text-center space-y-3">
              <div className="text-3xl">🌐</div>
              <div className="font-semibold">No sites yet</div>
              <div className="text-sm text-gray-400 max-w-sm mx-auto">
                Pick a .eo name, choose your website folder and publish. It takes about a minute.
              </div>
              <button onClick={() => setTab('publish')} className="px-4 py-2 bg-blue-600 hover:bg-blue-500 rounded-xl text-sm font-semibold">
                Publish your first site
              </button>
            </div>
          ) : (
            <>
              {entries.map(e => (
                <SiteCard
                  key={e.key}
                  site={e.site}
                  record={e.record}
                  dns={e.site?.custom_domain ? dnsStatuses[e.site.custom_domain] : undefined}
                  focus={focus}
                  onChanged={() => { load(); refreshNames(); }}
                  onPublish={publishTo}
                  onPreview={s => { setPreviewSite(s); setPreviewInput(s.custom_domain ?? s.name); }}
                  onRemove={setRemovingSite}
                />
              ))}
              <button
                onClick={() => setTab('publish')}
                className="w-full border-2 border-dashed border-gray-700 hover:border-blue-500/50 hover:text-white rounded-2xl py-3.5 text-sm text-gray-400 transition-colors"
              >
                + Publish another site
              </button>
            </>
          )}
          {namesErr && <div className="text-xs text-red-400">{namesErr}</div>}
        </div>
      )}

      {tab === 'publish' && (
        <div className="bg-gray-800 border border-gray-700 rounded-2xl p-5 space-y-6">
          <div className="space-y-3">
            <StepTitle n={1} title="Choose the address" done={isValidDomain} />
            <div className="flex gap-1 bg-gray-900 rounded-xl p-1 w-fit">
              {([['eo', '.eo name'], ['domain', 'My own domain']] as const).map(([m, label]) => (
                <button
                  key={m}
                  onClick={() => setMode(m)}
                  disabled={deploying}
                  className={`px-3.5 py-1.5 rounded-lg text-xs font-medium transition-colors ${mode === m ? 'bg-gray-700 text-white' : 'text-gray-400 hover:text-white'}`}
                >
                  {label}
                </button>
              ))}
            </div>
            {mode === 'eo' ? (
              <div className="space-y-3">
                <div className="flex items-center bg-gray-900 border border-gray-600 focus-within:border-blue-500 rounded-xl overflow-hidden transition-colors">
                  <input
                    value={nameInput}
                    onChange={e => setNameInput(e.target.value.replace(/\s/g, '').toLowerCase().replace(/\.eo$/, ''))}
                    placeholder="myshop"
                    disabled={deploying}
                    className="flex-1 bg-transparent px-4 py-3 text-sm outline-none font-mono disabled:opacity-50"
                  />
                  <span className="pr-4 text-sm text-gray-500 font-mono">.eo</span>
                </div>
                {freeNames.length > 0 && !nameInput && (
                  <div className="flex flex-wrap items-center gap-2 text-xs text-gray-500">
                    <span>Your names without a site:</span>
                    {freeNames.map(n => (
                      <button key={n.name} onClick={() => setNameInput(n.name)} className="font-mono px-2.5 py-1 rounded-lg bg-gray-900 border border-gray-700 hover:border-blue-500 text-gray-200">
                        {n.name}.eo
                      </button>
                    ))}
                  </div>
                )}
                {nameInput && !EO_NAME.test(nameInput) && (
                  <div className="text-xs text-gray-500">Use 3 to 63 lowercase letters, digits or hyphens.</div>
                )}
                {EO_NAME.test(nameInput) && ownsName && !existing && (
                  <div className="text-xs text-green-300">{nameInput}.eo is yours. Choose the folder below.</div>
                )}
                {EO_NAME.test(nameInput) && !ownsName && <EoNameCard name={nameInput} />}
              </div>
            ) : (
              <div className="space-y-1.5">
                <input
                  value={domainText}
                  onChange={e => setDomainText(e.target.value.replace(/\s/g, ''))}
                  placeholder="mysite.com"
                  disabled={deploying}
                  className="w-full bg-gray-900 border border-gray-600 focus:border-blue-500 rounded-xl px-4 py-3 text-sm outline-none font-mono transition-colors disabled:opacity-50"
                />
                <div className="text-xs text-gray-500">
                  After publishing, you point the domain's nameservers to Ego and this computer serves the site.
                </div>
              </div>
            )}
            {existing && (
              <div className="flex items-center justify-between gap-3 bg-yellow-500/10 border border-yellow-500/30 rounded-xl px-4 py-3 text-xs text-yellow-200">
                <span>{existing.custom_domain ?? `${existing.name}.eo`} already has a site. Publishing here replaces all of its files.</span>
                <button
                  onClick={() => openPanel(existing.name, 'update')}
                  className="shrink-0 px-3 py-1.5 rounded-lg bg-lime-500/20 hover:bg-lime-500/30 text-lime-300 font-semibold"
                >
                  Update it instead
                </button>
              </div>
            )}
          </div>

          <div className="space-y-3">
            <StepTitle n={2} title="Choose the website folder" done={selectedFolder !== null} />
            {deploying ? (
              <div className="border-2 border-dashed border-blue-500/40 rounded-xl py-8 text-center space-y-3">
                <div className="text-sm text-blue-300 font-medium">{deployProgress}</div>
                <div className="w-48 mx-auto bg-gray-700 rounded-full h-1 overflow-hidden">
                  <div className="bg-blue-500 h-1 rounded-full animate-pulse w-full" />
                </div>
              </div>
            ) : selectedFolder ? (
              <div className="flex items-center gap-3 border border-green-500/30 bg-green-500/5 rounded-xl px-4 py-3">
                <div className="text-2xl">📁</div>
                <div className="flex-1 min-w-0">
                  <div className="text-sm font-semibold text-green-300 truncate">{folderName}</div>
                  <div className="text-xs text-gray-500">
                    {folderFileCount > 0 ? `${folderFileCount} file${folderFileCount !== 1 ? 's' : ''}` : 'Reading…'}
                  </div>
                </div>
                <button onClick={pickFolder} className="text-xs px-3 py-1.5 rounded-lg bg-gray-700 hover:bg-gray-600">Change</button>
              </div>
            ) : (
              <button
                onClick={pickFolder}
                className="w-full border-2 border-dashed border-gray-600 hover:border-blue-500/50 rounded-xl py-8 text-center transition-colors"
              >
                <div className="text-3xl mb-2">📂</div>
                <div className="text-sm text-gray-300 font-medium">Select your website folder</div>
                <div className="text-xs text-gray-500 mt-1">HTML, CSS, JS and images, up to 2 GB. It needs an index.html.</div>
              </button>
            )}
          </div>

          <div className="space-y-3">
            <StepTitle n={3} title="Publish" done={false} />
            {error && <div className="text-sm text-red-400 bg-red-500/10 rounded-xl px-4 py-2.5">{error}</div>}
            <button
              onClick={deploy}
              disabled={!canDeploy}
              className="w-full py-3.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 disabled:cursor-not-allowed rounded-xl font-semibold text-sm transition-colors"
            >
              {deploying
                ? deployProgress || 'Publishing…'
                : !accessOk
                  ? 'Choose a plan to publish'
                  : !isValidDomain
                    ? 'Choose an address first'
                    : selectedFolder === null
                      ? 'Select the website folder'
                      : `Publish ${domain}`}
            </button>
            {!accessOk && (
              <button onClick={() => setTab('plan')} className="w-full text-xs text-gray-400 hover:text-white">See the plans</button>
            )}
          </div>
        </div>
      )}

      {tab === 'plan' && (
        <div className="space-y-4">
          {access && !access.has_access && (
            <div className="bg-red-500/10 border border-red-500/30 rounded-2xl px-5 py-4 space-y-1">
              <div className="text-sm font-semibold text-red-300">Free trial ended</div>
              <div className="text-xs text-gray-400">Choose a plan to publish new sites and keep your domains active.</div>
            </div>
          )}
          {access && access.in_trial && !access.has_plan && (
            <div className="bg-yellow-500/10 border border-yellow-500/30 rounded-2xl px-5 py-3 text-sm text-yellow-300">
              <span className="font-semibold">{access.trial_days_left} day{access.trial_days_left !== 1 ? 's' : ''} left</span>
              <span className="text-yellow-400/70 ml-2">in your free trial. Choose a plan to keep hosting.</span>
            </div>
          )}

          {myPlan && (
            <div className="bg-gray-800 border border-green-500/30 rounded-2xl p-5 flex items-center justify-between gap-4">
              <div className="flex items-center gap-4">
                <div className="w-11 h-11 rounded-xl bg-green-500/15 border border-green-500/30 flex items-center justify-center text-green-300 text-lg">✓</div>
                <div>
                  <div className="font-semibold"><span className="capitalize">{activePlan?.label ?? myPlan.tier}</span> plan</div>
                  <div className="text-xs text-gray-400 mt-0.5">
                    {activePlan ? `${activePlan.max_sites === 0 ? 'Unlimited' : activePlan.max_sites} sites · ${activePlan.max_storage_gb >= 1000 ? `${activePlan.max_storage_gb / 1000} TB` : `${activePlan.max_storage_gb} GB`} · ` : ''}
                    until {new Date(myPlan.expires_at * 1000).toLocaleDateString()}
                  </div>
                </div>
              </div>
              {!change?.switch_now ? (
                <div className="text-right text-[11px] text-gray-500 max-w-[13rem] leading-relaxed">
                  Does not renew by itself. It ends on its date.
                </div>
              ) : change.cancel_pending ? (
                <div className="text-right text-xs text-yellow-300 max-w-[13rem]">Cancellation is waiting for a block.</div>
              ) : confirmCancel ? (
                <div className="flex flex-col items-end gap-2 text-xs max-w-[15rem] text-right">
                  <span className="text-gray-400">
                    End the plan now? ${(change.unused_cents / 100).toFixed(2)} of unused time comes back as EGUSD.
                  </span>
                  <div className="flex items-center gap-3">
                    <button onClick={cancelPlan} disabled={cancelling} className="text-red-400 hover:text-red-300 font-semibold disabled:opacity-50">
                      {cancelling ? 'Sending…' : 'Yes, cancel'}
                    </button>
                    <button onClick={() => setConfirmCancel(false)} disabled={cancelling} className="text-gray-400 hover:text-white">No</button>
                  </div>
                </div>
              ) : (
                <button onClick={() => setConfirmCancel(true)} className="text-xs text-gray-500 hover:text-red-400 transition-colors">
                  Cancel plan
                </button>
              )}
            </div>
          )}

          {plans.length > 0 && (
            <div className="bg-gray-800 border border-gray-700 rounded-2xl p-5 space-y-5">
              <div className="flex items-center justify-between gap-4">
                <div>
                  <div className="font-semibold">{!myPlan ? 'Choose a plan' : change?.switch_now ? 'Extend or switch' : 'Extend or choose your next plan'}</div>
                  <div className="text-xs text-gray-400 mt-0.5">Paid in EGUSD · up to 4× cheaper than reseller hosting</div>
                </div>
                <div className="flex gap-1 bg-gray-900 rounded-xl p-1">
                  {[1, 3, 6, 12].map(m => (
                    <button
                      key={m}
                      onClick={() => setPlanMonths(m)}
                      className={`px-3 py-1.5 rounded-lg text-xs font-medium transition-colors ${planMonths === m ? 'bg-blue-600 text-white' : 'text-gray-400 hover:text-white'}`}
                    >
                      {m} mo
                    </button>
                  ))}
                </div>
              </div>

              <div className="grid grid-cols-3 gap-3">
                {plans.map(plan => {
                  const marketRate: Record<string, number> = { starter: 10.99, pro: 14.99, business: 26.99 };
                  const isActive  = myPlan?.tier === plan.tier;
                  const totalEgoc = (plan.egoc_per_month * planMonths).toLocaleString(undefined, { maximumFractionDigits: 2 });
                  const totalUsd  = (plan.usd_per_month * planMonths).toFixed(2);
                  const market    = ((marketRate[plan.tier] ?? 25) * planMonths).toFixed(2);
                  const label     = purchasing === plan.tier
                    ? 'Processing…'
                    : isActive
                      ? `Extend +${planMonths} mo`
                      : myPlan
                        ? `${change?.switch_now ? 'Switch now' : 'Next plan'} · ${planMonths} mo`
                        : `Subscribe · ${planMonths} mo`;
                  return (
                    <div
                      key={plan.tier}
                      className={`relative rounded-xl border p-4 flex flex-col gap-3 ${
                        isActive ? 'border-green-500/50 bg-green-500/5' : plan.tier === 'pro' ? 'border-blue-500/50 bg-blue-500/5' : 'border-gray-700 bg-gray-900/50'
                      }`}
                    >
                      {(isActive || plan.tier === 'pro') && (
                        <div className={`absolute -top-2.5 left-4 text-[10px] font-bold px-2 py-0.5 rounded-full ${isActive ? 'bg-green-600' : 'bg-blue-600'} text-white`}>
                          {isActive ? 'YOUR PLAN' : 'POPULAR'}
                        </div>
                      )}
                      <div>
                        <div className="font-semibold">{plan.label}</div>
                        <div className="text-xs text-gray-400 mt-0.5">
                          {plan.max_sites === 0 ? 'Unlimited' : plan.max_sites} sites · {plan.max_storage_gb >= 1000 ? `${plan.max_storage_gb / 1000} TB` : `${plan.max_storage_gb} GB`}
                        </div>
                      </div>
                      <div className="flex-1">
                        <div className="text-2xl font-bold">
                          {totalUsd}
                          <span className="text-xs font-normal text-emerald-400 ml-1">EGUSD</span>
                        </div>
                        <div className="text-[11px] text-gray-500 mt-0.5">≈ {totalEgoc} EGOC</div>
                        <div className="text-[11px] text-gray-500">resellers <span className="line-through decoration-gray-500">${market}</span></div>
                      </div>
                      <button
                        onClick={() => buyPlan(plan.tier)}
                        disabled={!!purchasing}
                        className={`w-full py-2 rounded-lg text-xs font-semibold transition-colors disabled:opacity-50 ${
                          isActive ? 'bg-green-600/30 hover:bg-green-600/50 text-green-200' : plan.tier === 'pro' ? 'bg-blue-600 hover:bg-blue-500' : 'bg-gray-700 hover:bg-gray-600'
                        }`}
                      >
                        {label}
                      </button>
                    </div>
                  );
                })}
              </div>

              {planError && <div className="text-xs text-red-400 bg-red-500/10 rounded-xl px-3 py-2">{planError}</div>}
              {planNotice && <div className="text-xs text-green-300 bg-green-500/10 rounded-xl px-3 py-2">{planNotice}</div>}
              {myPlan && (
                <div className="text-[11px] text-gray-400">
                  {change?.switch_now
                    ? 'Switching starts the new plan now. The unused part of your current plan is added to it as extra time.'
                    : `A new or different plan starts when your current one ends on ${new Date(myPlan.expires_at * 1000).toLocaleDateString()}.`}
                </div>
              )}
              <div className="text-[11px] text-gray-500">
                A plan keeps your sites online on other computers while this one is off, and adds its space to your sites' databases.
              </div>
            </div>
          )}
        </div>
      )}

      {previewSite && (
        <div className="fixed inset-0 z-50 flex flex-col bg-black/80 backdrop-blur-md">
          <div className="flex items-center gap-3 px-4 py-3 bg-gray-900 border-b border-gray-700 shrink-0">
            <div className="flex items-center gap-1.5 shrink-0">
              <button onClick={() => setPreviewSite(null)}
                className="w-3 h-3 rounded-full bg-red-500 hover:bg-red-400 transition-colors" />
              <div className="w-3 h-3 rounded-full bg-yellow-500/60" />
              <div className="w-3 h-3 rounded-full bg-green-500/60" />
            </div>
            <div className="flex items-center gap-1 shrink-0 text-gray-500">
              <button
                onClick={() => {
                  const frame = document.getElementById('ego-preview-frame') as HTMLIFrameElement | null;
                  if (frame) frame.src = frame.src;
                }}
                className="w-7 h-7 flex items-center justify-center hover:bg-gray-800 rounded-md text-sm" title="Reload">↻</button>
            </div>
            <div className="flex-1 flex items-center bg-gray-800 border border-gray-700 rounded-lg px-3 py-1.5 gap-2 min-w-0">
              <input
                value={previewInput}
                onChange={e => setPreviewInput(e.target.value)}
                onKeyDown={e => {
                  if (e.key === 'Enter') {
                    const frame = document.getElementById('ego-preview-frame') as HTMLIFrameElement | null;
                    if (frame) frame.src = previewSite.local_url;
                  }
                }}
                className="flex-1 bg-transparent text-sm text-gray-200 font-mono outline-none min-w-0"
              />
            </div>
            <button
              onClick={() => invoke('open_in_browser', { url: previewSite.local_url })}
              className="text-xs px-3 py-1.5 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded-lg shrink-0 transition-colors"
              title="Open in system browser"
            >
              ↗ Open
            </button>
            <button
              onClick={() => setPreviewSite(null)}
              className="text-xs px-3 py-1.5 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded-lg shrink-0 transition-colors"
            >
              Close
            </button>
          </div>
          <div className="flex items-center gap-1 px-4 py-2 bg-gray-900/80 border-b border-gray-800 shrink-0">
            {[
              { label: 'Desktop', w: '100%' },
              { label: 'Tablet', w: '768px' },
              { label: 'Phone', w: '390px' },
            ].map(vp => (
              <button
                key={vp.label}
                onClick={() => {
                  const wrap = document.getElementById('ego-preview-wrap');
                  if (wrap) wrap.style.width = vp.w;
                }}
                className="text-[11px] px-3 py-1 rounded-lg bg-gray-800 hover:bg-gray-700 text-gray-400 hover:text-white transition-colors"
              >
                {vp.label}
              </button>
            ))}
            <span className="ml-auto text-[11px] text-gray-600 font-mono">{previewSite.custom_domain ?? `${previewSite.name}.eo`}</span>
          </div>
          <div className="flex-1 overflow-auto bg-gray-950 flex justify-center py-4">
            <div
              id="ego-preview-wrap"
              className="h-full transition-all duration-300 bg-white rounded-t-lg overflow-hidden shadow-2xl"
              style={{ width: '100%' }}
            >
              {previewSite.local_url ? (
                <iframe
                  id="ego-preview-frame"
                  src={previewSite.local_url}
                  title="Site preview"
                  className="w-full h-full border-0"
                  sandbox="allow-scripts allow-same-origin allow-forms"
                />
              ) : (
                <div className="flex items-center justify-center h-full text-gray-400 text-sm">
                  <div className="text-center space-y-2">
                    <div className="text-4xl">🌐</div>
                    <p>No local preview yet.</p>
                    <p className="text-xs text-gray-600">The site may still be publishing.</p>
                  </div>
                </div>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
};

export default HostingPage;
