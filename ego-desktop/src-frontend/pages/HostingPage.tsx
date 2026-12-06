import React, { useState, useEffect, useRef } from 'react';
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

function VisitCard() {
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
    if (!isEo) return;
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
    <div className="bg-gray-800 rounded-2xl border border-gray-700 p-5 space-y-3">
      <div>
        <div className="font-semibold text-sm">Ego Browser</div>
        <div className="text-xs text-gray-400 mt-0.5">
          Open .eo sites and any other website. .eo sites come straight from the computers that keep them, with no server and no domain registrar.
        </div>
      </div>
      <div className="flex gap-2">
        <input
          value={input}
          onChange={e => setInput(e.target.value)}
          onKeyDown={e => { if (e.key === 'Enter') visit(); }}
          placeholder="myshop.eo, google.com or a search"
          className="flex-1 bg-gray-900 border border-gray-600 focus:border-blue-500 rounded-xl px-4 py-2.5 text-sm outline-none font-mono"
        />
        <button
          onClick={visit}
          disabled={!ok}
          className="px-4 py-2.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 rounded-xl text-sm font-semibold"
        >
          Open
        </button>
      </div>
      {isEo && (
        <button onClick={visitOutside} className="text-xs text-gray-400 hover:text-white underline">
          Open {name}.eo in my own browser instead
        </button>
      )}
      <label className="flex items-start gap-2 text-xs text-gray-400 cursor-pointer">
        <input type="checkbox" checked={share} onChange={e => toggleShare(e.target.checked)} className="mt-0.5" />
        <span>Help serve the sites I open. Other computers can fetch them from this one, and the network can see that this computer has them.</span>
      </label>
      {err && <div className="text-xs text-red-400">{err}</div>}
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

function MyEoNames({ sites, onPublish }: { sites: HostedSite[]; onPublish: (name: string) => void }) {
  const [names, setNames] = useState<EoNameRecord[] | null>(null);
  const [renewing, setRenewing] = useState<string | null>(null);
  const [search, setSearch] = useState('');
  const [err, setErr] = useState('');

  const refresh = () => {
    invoke<EoNameRecord[]>('my_eo_names')
      .then(list => setNames([...list].sort((a, b) => a.name.localeCompare(b.name))))
      .catch(e => setErr(String(e)));
  };

  useEffect(() => {
    refresh();
    const t = setInterval(refresh, 20_000);
    return () => clearInterval(t);
  }, []);

  const wanted = search.trim().toLowerCase().replace(/\.eo$/, '');
  const owned = names?.some(n => n.name === wanted) ?? false;
  const now = Date.now() / 1000;
  const visit = (name: string) => invoke('open_ego_browser', { address: `${name}.eo` }).catch(e => setErr(String(e)));

  return (
    <div className="bg-gray-800 rounded-2xl border border-gray-700 overflow-hidden">
      <div className="px-5 py-4 border-b border-gray-700 flex items-center justify-between">
        <h3 className="font-semibold text-sm">My .eo names</h3>
        <span className="text-xs text-gray-500">
          {names ? `${names.length} name${names.length !== 1 ? 's' : ''}` : ''}
        </span>
      </div>

      {names === null ? (
        <div className="px-5 py-6 text-center text-gray-500 text-sm animate-pulse">Reading your names from the chain…</div>
      ) : names.length === 0 ? (
        <div className="px-5 py-6 text-center text-sm text-gray-400">
          You don't own a .eo name yet. Search for one below. It shows up here as soon as a block confirms it.
        </div>
      ) : (
        <div className="divide-y divide-gray-700/50">
          {names.map(n => {
            const site = sites.find(s => s.name === n.name && !s.custom_domain);
            const days = Math.floor((n.expires_at - now) / 86_400);
            const until = new Date(n.expires_at * 1000).toLocaleDateString();
            return (
              <div key={n.name}>
                <div className="px-5 py-3 flex items-center gap-3">
                  <div className={`w-2.5 h-2.5 rounded-full shrink-0 ${site ? 'bg-green-400' : 'bg-gray-500'}`} />
                  <div className="flex-1 min-w-0">
                    <div className="font-mono text-sm font-semibold truncate">{n.name}.eo</div>
                    <div className="text-xs text-gray-500">
                      <span className={site ? 'text-green-400' : 'text-gray-400'}>{site ? 'Site published' : 'No site yet'}</span>
                      {' · '}
                      <span className={days < 0 ? 'text-red-300' : days < 30 ? 'text-yellow-300' : ''}>
                        {days < 0 ? `expired on ${until}, renew it now` : days < 30 ? `expires in ${days} day${days !== 1 ? 's' : ''}` : `yours until ${until}`}
                      </span>
                    </div>
                  </div>
                  {site ? (
                    <button onClick={() => visit(n.name)} className="px-3 py-1.5 bg-gray-700 hover:bg-gray-600 rounded-lg text-xs">
                      Open
                    </button>
                  ) : (
                    <button onClick={() => onPublish(n.name)} className="px-3 py-1.5 bg-blue-600 hover:bg-blue-500 rounded-lg text-xs font-semibold">
                      Publish a site
                    </button>
                  )}
                  <button
                    onClick={() => setRenewing(renewing === n.name ? null : n.name)}
                    className="px-3 py-1.5 bg-gray-700 hover:bg-gray-600 rounded-lg text-xs"
                  >
                    {renewing === n.name ? 'Close' : 'Renew'}
                  </button>
                </div>
                {renewing === n.name && (
                  <div className="px-5 pb-4">
                    <EoNameCard name={n.name} />
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}

      <div className="px-5 py-4 border-t border-gray-700 space-y-3">
        <label className="text-xs font-medium text-gray-400 block">Get a new .eo name</label>
        <div className="flex items-center bg-gray-900 border border-gray-600 focus-within:border-blue-500 rounded-xl overflow-hidden">
          <input
            value={search}
            onChange={e => setSearch(e.target.value.replace(/\s/g, '').toLowerCase())}
            placeholder="myshop"
            className="flex-1 bg-transparent px-4 py-2.5 text-sm outline-none font-mono"
          />
          <span className="pr-4 text-sm text-gray-500 font-mono">.eo</span>
        </div>
        {wanted && !EO_NAME.test(wanted) && (
          <div className="text-xs text-gray-500">Use 3 to 63 lowercase letters, digits or hyphens.</div>
        )}
        {EO_NAME.test(wanted) && !owned && <EoNameCard name={wanted} />}
        {owned && <div className="text-xs text-green-300">{wanted}.eo is already yours. It is in the list above.</div>}
      </div>

      {err && <div className="px-5 pb-4 text-xs text-red-400">{err}</div>}
    </div>
  );
}

const HostingPage: React.FC = () => {
  const [sites, setSites]         = useState<HostedSite[]>([]);
  const [loading, setLoading]     = useState(true);
  const [deploying, setDeploying] = useState(false);
  const [deployProgress, setDeployProgress] = useState('');
  const [error, setError]         = useState('');
  const [domainInput, setDomainInput] = useState('');
  const [selectedFolder, setSelectedFolder] = useState<string | null>(null);
  const [folderName, setFolderName]         = useState('');
  const [folderFileCount, setFolderFileCount] = useState(0);
  const [expandedSite, setExpandedSite] = useState<string | null>(null);
  const [justDeployed, setJustDeployed] = useState<{ domain: string; name: string } | null>(null);
  const [copiedUrl, setCopiedUrl] = useState('');
  const [removingSite, setRemovingSite] = useState<HostedSite | null>(null);
  const [dnsStatuses, setDnsStatuses] = useState<Record<string, 'pending' | 'live' | 'checking'>>({});
  const [plans, setPlans]             = useState<HostingPlanOption[]>([]);
  const [myPlan, setMyPlan]           = useState<ActiveHostingPlan | null>(null);
  const [planMonths, setPlanMonths]   = useState(1);

  const [purchasing, setPurchasing]   = useState('');
  const [planError, setPlanError]     = useState('');
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [access, setAccess]           = useState<HostingAccess | null>(null);
  const [previewSite, setPreviewSite] = useState<HostedSite | null>(null);
  const [previewInput, setPreviewInput] = useState('');
  const publishForm = useRef<HTMLDivElement>(null);

  const publishTo = (name: string) => {
    setDomainInput(`${name}.eo`);
    publishForm.current?.scrollIntoView({ behavior: 'smooth', block: 'center' });
  };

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
  }, []);

  useEffect(() => {
    if (sites.length > 0) checkDnsStatuses.current!(sites);
    const interval = setInterval(() => {
      if (sites.length > 0) checkDnsStatuses.current!(sites);
    }, 60_000);
    return () => clearInterval(interval);
  }, [sites]);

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

  const domain = domainInput.trim().toLowerCase()
    .replace(/^https?:\/\//, '').replace(/\/$/, '');
  const isEo = domain.endsWith('.eo');
  const eoName = isEo ? domain.slice(0, -3) : '';
  const isValidDomain = isEo ? EO_NAME.test(eoName) : domain.length >= 3 && domain.includes('.');
  const slug = isEo ? eoName : isValidDomain ? slugFromDomain(domain) : '';
  const accessOk  = !access || access.has_access;
  const canDeploy = !deploying && isValidDomain && selectedFolder !== null && accessOk;

  async function deploy() {
    if (!canDeploy || !selectedFolder) return;
    setDeploying(true);
    setError('');

    try {
      setDeployProgress('Preparing…');
      await invoke('deploy_site_begin', { name: slug });

      const entries = await readDir(selectedFolder, { recursive: true });
      const files   = flattenDir(entries, selectedFolder, selectedFolder);

      if (files.length === 0) { throw new Error('No files found in selected folder.'); }
      console.log('[deploy] files:', files.map(f => f.relativePath));

      const finalized: FinalizeFileEntry[] = [];
      let totalSize = 0;

      for (let i = 0; i < files.length; i++) {
        const file  = files[i];
        const label = file.name.length > 30 ? '…' + file.name.slice(-27) : file.name;
        setDeployProgress(`Uploading ${i + 1} / ${files.length} — ${label}`);

        const result = await invoke<{ cid: string; size: number }>('deploy_site_file', {
          name: slug,
          file: { path: file.relativePath, source_path: file.absolutePath, mime_type: mimeForFile(file.name) },
        });
        totalSize += result.size;

        if (totalSize > MAX_SITE_SIZE) { throw new Error('Total site size exceeds 2 GB.'); }

        finalized.push({ path: file.relativePath, cid: result.cid, mime_type: mimeForFile(file.name), size: result.size });
      }

      setDeployProgress('Publishing to network…');
      await invoke<HostedSite>('finalize_deploy', { name: slug, files: finalized });
      if (!isEo) await invoke('set_custom_domain', { name: slug, domain });

      setJustDeployed({ domain, name: slug });
      setDomainInput('');
      setSelectedFolder(null);
      setFolderName('');
      setFolderFileCount(0);
      load();
    } catch (e: any) {
      setError(String(e));
    } finally {
      setDeploying(false);
      setDeployProgress('');
    }
  }

  async function undeploy(site: HostedSite) {
    setRemovingSite(site);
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

  async function cancelPlan() {
    try {
      await invoke('cancel_hosting_plan');
      setMyPlan(null);
      setConfirmCancel(false);
    } catch (e: any) {
      setPlanError(String(e));
    }
  }

  async function buyPlan(tier: string) {
    setPurchasing(tier);
    setPlanError('');
    try {
      const plan = await invoke<ActiveHostingPlan>('purchase_hosting_plan', { tier, months: planMonths, payWithEgusd: true });
      setMyPlan(plan);
      invoke<HostingPlanOption[]>('get_hosting_plans').then(setPlans).catch(() => {});
      invoke<HostingAccess>('get_hosting_access').then(setAccess).catch(() => {});
    } catch (e: any) {
      setPlanError(String(e));
    } finally {
      setPurchasing('');
    }
  }

  function copyUrl(url: string) {
    navigator.clipboard.writeText(url).catch(() => {});
    setCopiedUrl(url);
    setTimeout(() => setCopiedUrl(''), 2000);
  }

  return (
    <div className="p-6 space-y-5 max-w-2xl mx-auto">

      {removingSite && (
        <RemoveModal
          site={removingSite}
          onConfirm={confirmUndeploy}
          onCancel={() => setRemovingSite(null)}
        />
      )}

      <div>
        <h2 className="text-xl font-bold">Web Hosting</h2>
        <p className="text-sm text-gray-400 mt-1">
          Publish a website on the Ego network. Use a free .eo name that anyone with Ego Desktop can open, or bring your own domain.
        </p>
      </div>

      {access && !access.has_plan && access.in_trial && access.trial_days_left <= 3 && access.trial_days_left > 0 && (
        <div className="bg-yellow-500/10 border border-yellow-500/30 rounded-2xl px-5 py-3 flex items-center justify-between text-sm">
          <div className="text-yellow-300">
            <span className="font-semibold">{access.trial_days_left} day{access.trial_days_left !== 1 ? 's' : ''} left</span>
            <span className="text-yellow-400/70 ml-2">in your free trial — subscribe to keep hosting.</span>
          </div>
          <span className="text-xs text-yellow-500">Free trial</span>
        </div>
      )}

      {access && !access.has_access && (
        <div className="bg-red-500/10 border border-red-500/30 rounded-2xl px-5 py-4 space-y-2">
          <div className="text-sm font-semibold text-red-300">Free trial expired</div>
          <div className="text-xs text-gray-400">
            Your 7-day free trial has ended. Subscribe to a plan below to deploy new sites and keep your domains active.
          </div>
        </div>
      )}

      {access && access.in_trial && access.trial_days_left > 3 && !access.has_plan && (
        <div className="bg-blue-500/8 border border-blue-500/20 rounded-2xl px-5 py-3 flex items-center justify-between text-xs text-blue-300">
          <span><span className="font-semibold">{access.trial_days_left} days</span> remaining in your free trial</span>
          <span className="text-blue-500">Free trial</span>
        </div>
      )}

      {plans.length > 0 && (
        <div className="bg-gray-800 rounded-2xl border border-gray-700 p-5 space-y-4">
          <div className="flex items-center justify-between">
            <div>
              <div className="font-semibold text-sm">Hosting Plans</div>
              <div className="text-xs text-gray-400 mt-0.5">Paid in EGOC · up to 4× cheaper than reseller hosting</div>
            </div>
            <div className="flex items-center gap-2 text-xs text-gray-400">
              <span>Duration:</span>
              {[1, 3, 6, 12].map(m => (
                <button
                  key={m}
                  onClick={() => setPlanMonths(m)}
                  className={`px-2.5 py-1 rounded-lg transition-colors ${planMonths === m ? 'bg-blue-600 text-white' : 'bg-gray-700 hover:bg-gray-600'}`}
                >
                  {m}mo
                </button>
              ))}
            </div>
          </div>

          {myPlan && (
            <div className="bg-green-500/10 border border-green-500/25 rounded-xl px-4 py-3 text-xs text-green-300 flex items-center justify-between">
              <div>
                <span className="font-semibold capitalize">{myPlan.tier}</span> plan active
                <span className="text-gray-400 ml-2">· expires {new Date(myPlan.expires_at * 1000).toLocaleDateString()}</span>
              </div>
              <div className="flex items-center gap-3">
                <span className="w-2 h-2 rounded-full bg-green-400 animate-pulse" />
                {confirmCancel ? (
                  <div className="flex items-center gap-2">
                    <span className="text-gray-400">Cancel subscription?</span>
                    <button onClick={cancelPlan} className="text-red-400 hover:text-red-300 font-semibold">Yes</button>
                    <button onClick={() => setConfirmCancel(false)} className="text-gray-400 hover:text-white">No</button>
                  </div>
                ) : (
                  <button
                    onClick={() => setConfirmCancel(true)}
                    className="text-gray-500 hover:text-red-400 transition-colors"
                  >
                    Unsubscribe
                  </button>
                )}
              </div>
            </div>
          )}

          <div className="grid grid-cols-3 gap-3">
            {plans.map(plan => {
              const marketRate: Record<string, number> = { starter: 10.99, pro: 14.99, business: 26.99 };
              const isActive   = myPlan?.tier === plan.tier;
              const isCurrent  = !!myPlan && myPlan.tier !== plan.tier;
              const totalEgoc  = (plan.egoc_per_month * planMonths).toFixed(4);
              const totalUsd   = (plan.usd_per_month * planMonths).toFixed(2);
              const market     = ((marketRate[plan.tier] ?? 25) * planMonths).toFixed(2);
              const btnLabel   = purchasing === plan.tier
                ? 'Processing…'
                : isActive
                  ? `Renew · +${planMonths}mo`
                  : isCurrent
                    ? `Switch · ${planMonths}mo`
                    : `Subscribe · ${planMonths}mo`;
              return (
                <div
                  key={plan.tier}
                  className={`rounded-xl border p-4 space-y-3 relative ${
                    isActive
                      ? 'border-green-500/40 bg-green-500/5'
                      : plan.tier === 'pro'
                        ? 'border-blue-500/50 bg-blue-500/5'
                        : 'border-gray-700 bg-gray-900/50'
                  }`}
                >
                  {isActive && (
                    <div className="absolute -top-2.5 left-1/2 -translate-x-1/2 bg-green-600 text-white text-[10px] font-bold px-2 py-0.5 rounded-full">
                      CURRENT
                    </div>
                  )}
                  {!isActive && plan.tier === 'pro' && (
                    <div className="absolute -top-2.5 left-1/2 -translate-x-1/2 bg-blue-600 text-white text-[10px] font-bold px-2 py-0.5 rounded-full">
                      POPULAR
                    </div>
                  )}
                  <div>
                    <div className="font-semibold text-sm">{plan.label}</div>
                    <div className="text-xs text-gray-500 mt-0.5">
                      {plan.max_sites === 0 ? 'Unlimited' : plan.max_sites} sites · {plan.max_storage_gb >= 1000 ? `${plan.max_storage_gb / 1000} TB` : `${plan.max_storage_gb} GB`}
                    </div>
                  </div>
                  <div>
                    {/* The plan costs dollars. The coin figure is what that converts to
                        today, so it is the approximation and belongs underneath. */}
                    <div className="text-lg font-bold">
                      {totalUsd}
                      <span className="text-xs font-normal text-emerald-400 ml-1">EGUSD</span>
                    </div>
                    <div className="text-xs text-gray-500">
                      ≈ {totalEgoc} EGOC · resellers pay ${market}
                    </div>
                  </div>
                  <button
                    onClick={() => buyPlan(plan.tier)}
                    disabled={!!purchasing}
                    className={`w-full py-2 rounded-lg text-xs font-semibold transition-colors disabled:opacity-50 ${
                      isActive
                        ? 'bg-green-600/30 hover:bg-green-600/50 text-green-300'
                        : plan.tier === 'pro'
                          ? 'bg-blue-600 hover:bg-blue-500'
                          : 'bg-gray-700 hover:bg-gray-600'
                    }`}
                  >
                    {btnLabel}
                  </button>
                </div>
              );
            })}
          </div>

          {planError && (
            <div className="text-xs text-red-400 bg-red-500/10 rounded-xl px-3 py-2">{planError}</div>
          )}
        </div>
      )}

      {justDeployed && (
        <div className="bg-green-500/10 border border-green-500/30 rounded-2xl p-5 space-y-4">
          <div className="flex items-center justify-between">
            <div className="font-semibold text-green-300">Published to the Ego network</div>
            <button onClick={() => setJustDeployed(null)} className="text-gray-500 hover:text-white text-xl leading-none">×</button>
          </div>
          {justDeployed.domain.endsWith('.eo')
            ? <EoNameCard name={justDeployed.name} />
            : <NsCard domain={justDeployed.domain} />}
        </div>
      )}

      <VisitCard />

      <MyEoNames sites={sites} onPublish={publishTo} />

      <div ref={publishForm} className="bg-gray-800 rounded-2xl border border-gray-700 p-5 space-y-4">

        <div>
          <label className="text-xs font-medium text-gray-400 block mb-1.5">Your domain</label>
          <input
            value={domainInput}
            onChange={e => setDomainInput(e.target.value.replace(/\s/g, ''))}
            placeholder="myshop.eo or mysite.com"
            disabled={deploying}
            className="w-full bg-gray-900 border border-gray-600 focus:border-blue-500 rounded-xl px-4 py-3 text-sm outline-none font-mono transition-colors disabled:opacity-50"
          />
          {isValidDomain && (
            <div className="mt-1.5 text-xs text-gray-500">
              {isEo
                ? 'After publishing, register the name on the Ego chain. Then anyone with Ego Desktop can open it.'
                : "After publishing, you point the domain's nameservers to Ego and this computer serves the site."}
            </div>
          )}
        </div>

        <div>
          <label className="text-xs font-medium text-gray-400 block mb-1.5">Website folder</label>

          {deploying ? (
            <div className="border-2 border-dashed border-blue-500/40 rounded-xl py-8 text-center space-y-3">
              <div className="text-2xl animate-pulse">🚀</div>
              <div className="text-sm text-blue-400 font-medium">{deployProgress}</div>
              <div className="w-48 mx-auto bg-gray-700 rounded-full h-1">
                <div className="bg-blue-500 h-1 rounded-full animate-pulse w-full" />
              </div>
            </div>
          ) : selectedFolder ? (
            <div className="border-2 border-dashed border-green-500/40 rounded-xl py-5 px-4 text-center space-y-2">
              <div className="text-green-400 font-semibold text-sm">{folderName}</div>
              <div className="text-xs text-gray-500">
                {folderFileCount > 0 ? `${folderFileCount} file${folderFileCount !== 1 ? 's' : ''}` : 'Reading…'}
              </div>
              <button
                className="text-xs text-gray-500 underline"
                onClick={() => { setSelectedFolder(null); setFolderName(''); setFolderFileCount(0); }}
              >
                Change folder
              </button>
            </div>
          ) : (
            <button
              onClick={pickFolder}
              className="w-full border-2 border-dashed border-gray-600 hover:border-blue-500/50 rounded-xl py-10 text-center transition-colors"
            >
              <div className="text-4xl mb-3">📂</div>
              <div className="text-sm text-gray-300 font-medium">Click to select your website folder</div>
              <div className="text-xs text-gray-500 mt-1">HTML, CSS, JS, images — up to 2 GB</div>
            </button>
          )}
        </div>

        {error && (
          <div className="text-sm text-red-400 bg-red-500/10 rounded-xl px-4 py-2.5">{error}</div>
        )}

        <button
          onClick={deploy}
          disabled={!canDeploy}
          className="w-full py-3.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 disabled:cursor-not-allowed rounded-xl font-semibold text-sm transition-colors"
        >
          {deploying
            ? deployProgress || 'Deploying…'
            : !accessOk
              ? 'Subscribe to a plan to deploy'
              : !isValidDomain
                ? 'Enter a .eo name or your domain to continue'
                : selectedFolder === null
                  ? 'Select your website folder'
                  : `Publish ${domain}`}
        </button>
      </div>

      {(loading || sites.length > 0) && (
        <div className="bg-gray-800 rounded-2xl border border-gray-700 overflow-hidden">
          <div className="px-5 py-4 border-b border-gray-700 flex items-center justify-between">
            <h3 className="font-semibold text-sm">Published Sites</h3>
            <span className="text-xs text-gray-500">{sites.length} site{sites.length !== 1 ? 's' : ''}</span>
          </div>

          {loading ? (
            <div className="px-5 py-8 text-center text-gray-500 text-sm animate-pulse">Loading…</div>
          ) : (
            <div className="divide-y divide-gray-700/50">
              {sites.map(site => {
                const displayDomain = site.custom_domain ?? `${site.name}.eo`;
                const publicUrl = site.custom_domain ? `https://${site.custom_domain}` : site.local_url;

                return (
                  <div key={site.name}>
                    <div className="flex items-center gap-3 px-5 py-4">
                      <div className="w-9 h-9 rounded-xl bg-gradient-to-br from-blue-500 to-purple-600 flex items-center justify-center text-sm font-bold shrink-0">
                        {displayDomain.charAt(0).toUpperCase()}
                      </div>
                      <div className="flex-1 min-w-0">
                        <div className="flex items-center gap-2">
                          <div className="text-sm font-semibold font-mono truncate">{displayDomain}</div>
                          {site.custom_domain && (() => {
                            const status = dnsStatuses[site.custom_domain];
                            if (status === 'live') return (
                              <span className="shrink-0 flex items-center gap-1 text-xs font-medium text-green-400 bg-green-400/10 border border-green-400/25 rounded-full px-2 py-0.5">
                                <span className="w-1.5 h-1.5 rounded-full bg-green-400 animate-pulse" />
                                Live
                              </span>
                            );
                            return (
                              <span className="shrink-0 flex items-center gap-1 text-xs font-medium text-yellow-400 bg-yellow-400/10 border border-yellow-400/25 rounded-full px-2 py-0.5">
                                <span className="w-1.5 h-1.5 rounded-full bg-yellow-400" />
                                Pending
                              </span>
                            );
                          })()}
                        </div>
                        <div className="text-xs text-gray-500 mt-0.5">
                          {site.file_count} files · {fmtBytes(site.total_size)} · {timeAgo(site.updated_at)}
                        </div>
                      </div>
                      <div className="flex items-center gap-1.5 shrink-0">
                        <button
                          onClick={() => copyUrl(publicUrl)}
                          className="text-xs px-2.5 py-1.5 bg-gray-700 hover:bg-gray-600 rounded-lg transition-colors"
                        >
                          {copiedUrl === publicUrl ? '✓' : 'Copy URL'}
                        </button>
                        <button
                          onClick={() => { setPreviewSite(site); setPreviewInput(site.custom_domain ?? site.name); }}
                          className="text-xs px-2.5 py-1.5 bg-blue-600/20 hover:bg-blue-600/40 text-blue-300 rounded-lg transition-colors"
                        >
                          Preview
                        </button>
                        <button
                          onClick={() => setExpandedSite(expandedSite === site.name ? null : site.name)}
                          className="text-xs px-2 py-1.5 text-gray-500 hover:text-white rounded-lg transition-colors"
                        >
                          {expandedSite === site.name ? '▲' : '▼'}
                        </button>
                        <button
                          onClick={() => undeploy(site)}
                          className="text-xs px-2.5 py-1.5 text-red-400 hover:bg-red-500/20 rounded-lg transition-colors"
                        >
                          Remove
                        </button>
                      </div>
                    </div>

                    {expandedSite === site.name && (
                      <div className="px-5 pb-4 space-y-3">
                        {site.custom_domain && <NsCard domain={site.custom_domain} />}
                        <EoNameCard name={site.name} />
                        <div className="bg-gray-900 rounded-xl overflow-hidden">
                          <div className="max-h-36 overflow-y-auto divide-y divide-gray-700/30">
                            {site.files.map(f => (
                              <div key={f.path} className="flex justify-between px-3 py-1.5 text-xs">
                                <span className="font-mono text-gray-300">{f.path}</span>
                                <span className="text-gray-500 shrink-0 ml-3">{fmtBytes(f.size)}</span>
                              </div>
                            ))}
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}
      {/* ── In-app site preview modal ── */}
      {previewSite && (
        <div className="fixed inset-0 z-50 flex flex-col bg-black/80 backdrop-blur-md">
          {/* Browser chrome */}
          <div className="flex items-center gap-3 px-4 py-3 bg-gray-900 border-b border-gray-700 shrink-0">
            {/* Traffic lights */}
            <div className="flex items-center gap-1.5 shrink-0">
              <button onClick={() => setPreviewSite(null)}
                className="w-3 h-3 rounded-full bg-red-500 hover:bg-red-400 transition-colors" />
              <div className="w-3 h-3 rounded-full bg-yellow-500/60" />
              <div className="w-3 h-3 rounded-full bg-green-500/60" />
            </div>

            {/* Back / Forward / Reload */}
            <div className="flex items-center gap-1 shrink-0 text-gray-500">
              <button className="w-7 h-7 flex items-center justify-center hover:bg-gray-800 rounded-md text-sm" title="Back">‹</button>
              <button className="w-7 h-7 flex items-center justify-center hover:bg-gray-800 rounded-md text-sm" title="Forward">›</button>
              <button
                onClick={() => {
                  const frame = document.getElementById('ego-preview-frame') as HTMLIFrameElement | null;
                  if (frame) frame.src = frame.src;
                }}
                className="w-7 h-7 flex items-center justify-center hover:bg-gray-800 rounded-md text-sm" title="Reload">↻</button>
            </div>

            {/* Address bar */}
            <div className="flex-1 flex items-center bg-gray-800 border border-gray-700 rounded-lg px-3 py-1.5 gap-2 min-w-0">
              <span className="text-green-400 text-xs shrink-0">🔒</span>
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

            {/* Open in real browser */}
            <button
              onClick={() => invoke('open_in_browser', { url: previewSite.local_url })}
              className="text-xs px-3 py-1.5 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded-lg shrink-0 transition-colors"
              title="Open in system browser"
            >
              ↗ Open
            </button>
          </div>

          {/* Viewport tabs for responsive preview */}
          <div className="flex items-center gap-1 px-4 py-2 bg-gray-900/80 border-b border-gray-800 shrink-0">
            {[
              { label: '🖥 Desktop', w: '100%' },
              { label: '📱 Mobile', w: '390px' },
              { label: '📟 Tablet', w: '768px' },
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
            <span className="ml-auto text-[11px] text-gray-600 font-mono">{previewSite.custom_domain ?? previewSite.name}</span>
          </div>

          {/* iframe area */}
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
                    <p>No local preview URL available.</p>
                    <p className="text-xs text-gray-600">The site may still be deploying.</p>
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
