import { useState, useEffect, useRef, useCallback } from 'react';
import { useNavigate } from 'react-router-dom';
import { useTheme, useWallet } from '../App';
import { RPC_URL } from '../config';
import Editor, { loader } from '@monaco-editor/react';
import * as monaco from 'monaco-editor';
import editorWorker from 'monaco-editor/esm/vs/editor/editor.worker?worker';
import { invoke } from '@tauri-apps/api/tauri';

(self as any).MonacoEnvironment = {
  getWorker() { return new editorWorker(); },
};
loader.config({ monaco });
import { open as dialogOpen } from '@tauri-apps/api/dialog';
import { readDir, readTextFile, writeTextFile, createDir, type FileEntry } from '@tauri-apps/api/fs';
import { addrPrefix } from '../lib/network';

interface ProjectFile {
  name: string;
  content: string;
  language: string;
}

interface Project {
  name: string;
  files: Record<string, ProjectFile>;
}

interface CompileResult {
  success: boolean;
  wasm_hex?: string;
  size?: number;
  error?: string;
}

interface DeployResult {
  contract_address: string;
  tx_hash?: string;
}

interface DryRunResult {
  contract_address: string;
  ru_used: number;
  already_deployed: boolean;
}

interface ConsoleLog {
  ts: string;
  level: 'info' | 'error' | 'success';
  msg: string;
}

type RightTab = 'build' | 'deploy' | 'abi' | 'preview';
type DeployNetwork = 'testnet' | 'mainnet';

const GUESTBOOK_CONTRACT = `contract Guestbook {
    pub fn init() {
        storage.set("entries", 0);
    }

    pub fn sign(message: String) {
        let n: u64 = storage.get_u64("entries");
        storage.set("entries", n + 1);
        events.emit("signed", n + 1);
    }

    pub fn entries() -> u64 {
        return storage.get_u64("entries");
    }
}
`;

const GUESTBOOK_FRONTEND = `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>Guestbook</title>
<style>
  body{font-family:system-ui,sans-serif;max-width:560px;margin:32px auto;padding:0 16px;background:#0f1117;color:#e7e9ee}
  h1{font-size:22px;margin:0 0 4px}
  .sub{color:#8b93a7;font-size:13px;margin:0 0 20px}
  textarea{width:100%;box-sizing:border-box;min-height:70px;padding:10px;border-radius:10px;border:1px solid #2a3040;background:#161a24;color:#e7e9ee;font:inherit;resize:vertical}
  button{padding:9px 16px;border:0;border-radius:10px;background:#3b82f6;color:#fff;font-weight:600;cursor:pointer}
  button:disabled{opacity:.5;cursor:default}
  .row{display:flex;justify-content:space-between;align-items:center;gap:8px;font-size:12px;color:#8b93a7;margin-top:8px}
  .entry{border:1px solid #232838;border-radius:12px;padding:10px 12px;margin-top:10px;background:#131722}
  .entry .row{margin-top:0}
  .msg{white-space:pre-wrap;word-break:break-word;margin-top:4px}
  .pending{border-style:dashed;opacity:.7}
  .note{font-size:12px;color:#f59e0b;margin-top:8px;min-height:16px}
</style>
</head>
<body>
<h1>Guestbook</h1>
<p class="sub"><span id="count">…</span> entries. Every message is a signed transaction that every node keeps.</p>
<textarea id="msg" maxlength="280" placeholder="Leave a message"></textarea>
<div class="row"><span id="left">280 left</span><button id="sign">Sign the guestbook</button></div>
<div class="note" id="note"></div>
<div id="list"></div>
<script>
const $ = id => document.getElementById(id);
const pending = [];

function text(hex) {
  const bytes = new Uint8Array((hex.match(/.{2}/g) || []).map(b => parseInt(b, 16)));
  return new TextDecoder().decode(bytes);
}

function short(a) {
  return a.length > 16 ? a.slice(0, 10) + '…' + a.slice(-4) : a;
}

function card(from, when, message, waiting) {
  const d = document.createElement('div');
  d.className = 'entry' + (waiting ? ' pending' : '');
  const row = document.createElement('div');
  row.className = 'row';
  const who = document.createElement('span');
  who.textContent = short(from);
  const at = document.createElement('span');
  at.textContent = waiting ? 'waiting for its block to be final…' : new Date(when * 1000).toLocaleString();
  row.append(who, at);
  const m = document.createElement('div');
  m.className = 'msg';
  m.textContent = message;
  d.append(row, m);
  return d;
}

async function refresh() {
  if (!window.ego) {
    $('note').textContent = 'Open this page in Ego Browser, or in the Ego Desktop dApp IDE preview.';
    return;
  }
  try {
    const [count, activity] = await Promise.all([ego.read('entries'), ego.activity(100)]);
    $('count').textContent = count.value;
    const signed = activity.filter(a => a.ok && a.entrypoint === 'sign');
    const landed = new Set(signed.map(a => a.tx_hash));
    for (let i = pending.length - 1; i >= 0; i--) {
      if (landed.has(pending[i].tx)) pending.splice(i, 1);
    }
    const list = $('list');
    list.replaceChildren();
    pending.forEach(p => list.append(card(p.from, 0, p.message, true)));
    signed.forEach(a => list.append(card(a.from, a.timestamp, text(a.args_hex), false)));
    $('note').textContent = '';
  } catch (e) {
    $('note').textContent = e.message;
  }
}

$('msg').addEventListener('input', () => {
  $('left').textContent = (280 - $('msg').value.length) + ' left';
});

$('sign').addEventListener('click', async () => {
  const message = $('msg').value.trim();
  if (!message) return;
  $('sign').disabled = true;
  try {
    const sent = await ego.send('sign', message);
    pending.unshift({ tx: sent.txHash, message, from: await ego.account() });
    $('msg').value = '';
    $('left').textContent = '280 left';
    refresh();
  } catch (e) {
    $('note').textContent = e.message;
  } finally {
    $('sign').disabled = false;
  }
});

refresh();
setInterval(refresh, 8000);
</script>
</body>
</html>
`;

const NOTARY_CONTRACT = `contract Notary {
    pub fn init() {
        storage.set("count", 0);
    }

    pub fn notarize(fingerprint: String) {
        let n: u64 = storage.get_u64("count");
        storage.set("count", n + 1);
        events.emit("notarized", n + 1);
    }

    pub fn count() -> u64 {
        return storage.get_u64("count");
    }
}
`;

const NOTARY_FRONTEND = `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<title>Notary</title>
<style>
  body{font-family:system-ui,sans-serif;max-width:560px;margin:32px auto;padding:0 16px;background:#0f1117;color:#e7e9ee}
  h1{font-size:22px;margin:0 0 4px}
  .sub{color:#8b93a7;font-size:13px;margin:0 0 20px}
  .card{border:1px solid #232838;border-radius:12px;padding:14px;background:#131722;margin-top:12px}
  .fp{font:12px ui-monospace,Consolas,monospace;color:#2dd4bf;word-break:break-all}
  .ok{color:#c6f432;font-weight:600}
  button{padding:9px 16px;border:0;border-radius:10px;background:#3b82f6;color:#fff;font-weight:600;cursor:pointer;margin-top:10px}
  button:disabled{opacity:.5;cursor:default}
  .note{font-size:12px;color:#f59e0b;margin-top:8px;min-height:16px}
</style>
</head>
<body>
<h1>Notary</h1>
<p class="sub"><span id="count">…</span> documents notarized. Only a file's SHA-256 fingerprint goes on chain, never the file.</p>
<input type="file" id="file">
<div class="card" id="result" hidden>
  <div class="fp" id="fp"></div>
  <div id="status"></div>
  <button id="go" hidden>Notarize</button>
</div>
<div class="note" id="note"></div>
<script>
const $ = id => document.getElementById(id);
let fp = '';

function text(hex) {
  const bytes = new Uint8Array((hex.match(/.{2}/g) || []).map(b => parseInt(b, 16)));
  return new TextDecoder().decode(bytes);
}

async function proof(f) {
  const list = await ego.activity(1000);
  const hits = list.filter(a => a.ok && a.entrypoint === 'notarize' && text(a.args_hex) === 'sha256:' + f);
  return hits.sort((a, b) => a.height - b.height)[0];
}

async function check() {
  if (!fp) return;
  $('result').hidden = false;
  $('fp').textContent = 'SHA-256 ' + fp;
  const p = await proof(fp);
  if (p) {
    $('status').textContent = 'Notarized on ' + new Date(p.timestamp * 1000).toLocaleString() + ' in block ' + p.height + ' by ' + p.from;
    $('status').className = 'ok';
    $('go').hidden = true;
  } else {
    $('status').textContent = 'Not notarized yet.';
    $('status').className = '';
    $('go').hidden = false;
  }
  $('count').textContent = (await ego.read('count')).value;
}

$('file').addEventListener('change', async () => {
  const f = $('file').files[0];
  if (!f) return;
  const digest = await crypto.subtle.digest('SHA-256', await f.arrayBuffer());
  fp = Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, '0')).join('');
  try { await check(); } catch (e) { $('note').textContent = e.message; }
});

$('go').addEventListener('click', async () => {
  $('go').disabled = true;
  try {
    await ego.send('notarize', 'sha256:' + fp);
    $('status').textContent = 'Sent. Waiting for its block to be final…';
    const wait = setInterval(async () => {
      if (await proof(fp)) { clearInterval(wait); check(); }
    }, 6000);
  } catch (e) {
    $('note').textContent = e.message;
  } finally {
    $('go').disabled = false;
  }
});

if (window.ego) ego.read('count').then(c => { $('count').textContent = c.value; }).catch(e => { $('note').textContent = e.message; });
else $('note').textContent = 'Open this page in Ego Browser, or in the Ego Desktop dApp IDE preview.';
</script>
</body>
</html>
`;

const TEMPLATES = [
  {
    name: 'Guestbook',
    icon: '📖',
    description: 'A working dApp: anyone can sign, every node keeps the messages. Includes a frontend.',
    files: {
      'src/main.urego': GUESTBOOK_CONTRACT,
      'frontend/index.html': GUESTBOOK_FRONTEND,
      'ego.toml': `[project]\nname = "guestbook"\nversion = "0.1.0"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
    },
  },
  {
    name: 'Notary',
    icon: '🧾',
    description: "Proves a document existed: keeps its fingerprint with the block time. DocScan's Notarize uses it.",
    files: {
      'src/main.urego': NOTARY_CONTRACT,
      'frontend/index.html': NOTARY_FRONTEND,
      'ego.toml': `[project]
name = "notary"
version = "0.1.0"

[network]
testnet = "https://rpc.egoblockchain.com"
`,
    },
  },
  {
    name: 'EGO-20 Token',
    icon: '🪙',
    description: 'Fungible token with mint, burn and supply tracking',
    files: {
      'src/main.urego': `// EGO-20 Fungible Token\n// Uses u64 for all amounts (1 EGOC = 1_000_000 uEGOC)\ncontract MyToken {\n    pub fn init(supply: u64) {\n        storage.set("supply", supply);\n        storage.set("minted", 0);\n        storage.set("burned", 0);\n    }\n\n    pub fn mint(amount: u64) {\n        let minted: u64 = storage.get_u64("minted");\n        let supply: u64 = storage.get_u64("supply");\n        assert(minted + amount <= supply, "exceeds supply");\n        storage.set("minted", minted + amount);\n        events.emit("minted", amount);\n    }\n\n    pub fn burn(amount: u64) {\n        let minted: u64 = storage.get_u64("minted");\n        let burned: u64 = storage.get_u64("burned");\n        assert(minted - burned >= amount, "insufficient");\n        storage.set("burned", burned + amount);\n        events.emit("burned", amount);\n    }\n\n    pub fn total_supply() -> u64 {\n        return storage.get_u64("supply");\n    }\n\n    pub fn circulating() -> u64 {\n        let minted: u64 = storage.get_u64("minted");\n        let burned: u64 = storage.get_u64("burned");\n        return minted - burned;\n    }\n}`,
      'frontend/index.html': `<!DOCTYPE html>\n<html>\n<head><title>My Token dApp</title>\n<style>body{font-family:sans-serif;max-width:600px;margin:40px auto;background:#0f0f1a;color:white;}input,button{padding:8px 12px;border-radius:8px;border:1px solid #333;background:#1a1a2e;color:white;margin:4px;}button{background:#7c3aed;cursor:pointer;border:none;}</style>\n</head>\n<body>\n<h1>🪙 My Token</h1>\n<p>Deploy the contract and call <code>init(supply)</code> to set up your token.</p>\n<p>Use <code>mint(amount)</code> and <code>burn(amount)</code> to manage supply.</p>\n</body>\n</html>`,
      'ego.toml': `[project]\nname = "my-token"\nversion = "0.1.0"\nstandard = "EGO-20"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
    },
  },
  {
    name: 'Hello World',
    icon: '👋',
    description: 'Minimal counter contract to get started',
    files: {
      'src/main.urego': `// Hello World — your first Ego contract\ncontract HelloWorld {\n    pub fn init() {\n        storage.set("visits", 0);\n    }\n\n    pub fn visit() {\n        let v: u64 = storage.get_u64("visits");\n        storage.set("visits", v + 1);\n        emit Visited { count: v + 1 };\n    }\n\n    pub fn get_visits() -> u64 {\n        return storage.get_u64("visits");\n    }\n}`,
      'frontend/index.html': `<!DOCTYPE html>\n<html>\n<head><title>Hello World dApp</title>\n<style>body{font-family:sans-serif;max-width:500px;margin:60px auto;background:#0f0f1a;color:white;text-align:center;}button{padding:10px 16px;border-radius:10px;background:#7c3aed;color:white;border:none;cursor:pointer;font-weight:bold;margin:6px;}</style>\n</head>\n<body>\n<h1>👋 Hello World</h1>\n<p>Deploy the contract, call <code>init()</code>, then <code>visit()</code> to increment the counter.</p>\n<p>Read the count with <code>get_visits()</code>.</p>\n</body>\n</html>`,
      'ego.toml': `[project]\nname = "hello-world"\nversion = "0.1.0"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
    },
  },
  {
    name: 'Escrow',
    icon: '🤝',
    description: 'Lock an amount with release or refund',
    files: {
      'src/main.urego': `// Simple Escrow Contract\n// Status: 0 = active, 1 = released, 2 = refunded\ncontract Escrow {\n    pub fn init(amount: u64, deadline: u64) {\n        storage.set("amount", amount);\n        storage.set("deadline", deadline);\n        storage.set("released", 0);\n        storage.set("refunded", 0);\n    }\n\n    pub fn release() {\n        let released: u64 = storage.get_u64("released");\n        let refunded: u64 = storage.get_u64("refunded");\n        assert(released == 0, "already released");\n        assert(refunded == 0, "already refunded");\n        storage.set("released", 1);\n        let amt: u64 = storage.get_u64("amount");\n        emit Released { amount: amt };\n    }\n\n    pub fn refund() {\n        let released: u64 = storage.get_u64("released");\n        let refunded: u64 = storage.get_u64("refunded");\n        assert(released == 0, "already released");\n        assert(refunded == 0, "already refunded");\n        storage.set("refunded", 1);\n        let amt: u64 = storage.get_u64("amount");\n        emit Refunded { amount: amt };\n    }\n\n    pub fn get_amount() -> u64 {\n        return storage.get_u64("amount");\n    }\n\n    pub fn get_status() -> u64 {\n        let r: u64 = storage.get_u64("released");\n        let f: u64 = storage.get_u64("refunded");\n        if r == 1 {\n            return 1;\n        } else {\n            if f == 1 {\n                return 2;\n            } else {\n                return 0;\n            }\n        }\n    }\n}`,
      'ego.toml': `[project]\nname = "escrow"\nversion = "0.1.0"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
    },
  },
  {
    name: 'DAO Vote',
    icon: '🗳️',
    description: 'Simple on-chain yes/no voting',
    files: {
      'src/main.urego': `// Simple DAO Voting\n// active: 1 = open, 0 = closed\n// get_winner: 1 = yes wins, 0 = no wins / tied\ncontract SimpleDAO {\n    pub fn init() {\n        storage.set("yes_votes", 0);\n        storage.set("no_votes", 0);\n        storage.set("active", 1);\n    }\n\n    pub fn vote_yes() {\n        let active: u64 = storage.get_u64("active");\n        assert(active == 1, "voting closed");\n        let yes: u64 = storage.get_u64("yes_votes");\n        storage.set("yes_votes", yes + 1);\n        events.emit("voted", 1);\n    }\n\n    pub fn vote_no() {\n        let active: u64 = storage.get_u64("active");\n        assert(active == 1, "voting closed");\n        let no: u64 = storage.get_u64("no_votes");\n        storage.set("no_votes", no + 1);\n        events.emit("voted", 0);\n    }\n\n    pub fn close() {\n        storage.set("active", 0);\n        events.emit("closed", 0);\n    }\n\n    pub fn get_yes() -> u64 {\n        return storage.get_u64("yes_votes");\n    }\n\n    pub fn get_no() -> u64 {\n        return storage.get_u64("no_votes");\n    }\n\n    pub fn get_winner() -> u64 {\n        let yes: u64 = storage.get_u64("yes_votes");\n        let no: u64 = storage.get_u64("no_votes");\n        if yes > no {\n            return 1;\n        } else {\n            return 0;\n        }\n    }\n}`,
      'ego.toml': `[project]\nname = "dao-vote"\nversion = "0.1.0"\nstandard = "EGO-8"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
    },
  },
];

function getLanguage(filename: string): string {
  const ext = filename.split('.').pop()?.toLowerCase() ?? '';
  switch (ext) {
    case 'urego': return 'rust';
    case 'html': return 'html';
    case 'js': return 'javascript';
    case 'ts': return 'typescript';
    case 'toml': return 'ini';
    default: return 'plaintext';
  }
}

function getFileIcon(filename: string): string {
  const ext = filename.split('.').pop()?.toLowerCase() ?? '';
  switch (ext) {
    case 'urego': return '📄';
    case 'html': return '🌐';
    case 'js':
    case 'ts': return '📜';
    case 'toml': return '⚙️';
    default: return '📄';
  }
}

function nowTs(): string {
  return new Date().toLocaleTimeString('en-US', { hour12: false });
}

function encodeInitArgs(raw: string): string {
  const s = raw.trim();
  if (!s) return '';

  if (s.startsWith('0x') || s.startsWith('0X')) return s.slice(2);

  if (/^[0-9a-fA-F]+$/.test(s) && s.length % 2 === 0) return s;

  const parts = s.split(/\s+/);
  if (parts.every(p => /^\d+$/.test(p))) {
    return parts.map(p => {
      const n = BigInt(p);
      const bytes = new Uint8Array(8);
      let rem = n;
      for (let i = 0; i < 8; i++) { bytes[i] = Number(rem & 0xffn); rem >>= 8n; }
      return Array.from(bytes).map(b => b.toString(16).padStart(2, '0')).join('');
    }).join('');
  }
  return s;
}

function extractABI(source: string): string[] {
  const matches = [...source.matchAll(/pub fn (\w+)\s*\(([^)]*)\)(?:\s*->\s*([^{]+))?/g)];
  return matches.map((m) => {
    const name = m[1];
    const args = m[2].trim();
    const ret = m[3]?.trim();
    return ret ? `${name}(${args}) → ${ret}` : `${name}(${args})`;
  });
}

function buildProjectFromTemplate(tpl: (typeof TEMPLATES)[number]): Project {
  const files: Record<string, ProjectFile> = {};
  for (const [path, content] of Object.entries(tpl.files)) {
    files[path] = { name: path.split('/').pop()!, content, language: getLanguage(path) };
  }
  return { name: tpl.name, files };
}

const STORAGE_KEY = 'ego-ide-projects';
const MAX_IMPORT_FILES = 200;

/** Strip path-traversal segments so user input can't escape the project root. */
function sanitizeFilePath(p: string): string {
  return p
    .split('/')
    .filter(seg => seg !== '..' && seg !== '.' && seg.trim() !== '')
    .join('/');
}

function loadProjects(): Record<string, Project> {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) return JSON.parse(raw) as Record<string, Project>;
  } catch {

  }
  return {};
}

function saveProjects(projects: Record<string, Project>): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(projects));
  } catch (e) {
    console.error('[IDE] Failed to save projects to localStorage:', e);
  }
}

interface DeleteConfirmProps {
  path: string;
  onConfirm: () => void;
  onCancel: () => void;
}

function DeleteConfirm({ path, onConfirm, onCancel }: DeleteConfirmProps) {
  return (
    <div className="fixed inset-0 bg-black/60 z-50 flex items-center justify-center p-4">
      <div className="bg-gray-800 border border-gray-600 rounded-xl shadow-2xl p-5 w-80 space-y-4">
        <div className="text-white font-semibold text-sm">Delete file?</div>
        <div className="text-gray-400 text-xs font-mono break-all bg-gray-900 rounded px-2 py-1.5">
          {path}
        </div>
        <div className="text-gray-400 text-xs">This cannot be undone.</div>
        <div className="flex gap-2 justify-end">
          <button
            onClick={onCancel}
            className="px-4 py-1.5 bg-gray-700 hover:bg-gray-600 text-white text-xs rounded-lg transition-colors"
          >
            Cancel
          </button>
          <button
            onClick={onConfirm}
            className="px-4 py-1.5 bg-red-600 hover:bg-red-500 text-white text-xs rounded-lg transition-colors"
          >
            Delete
          </button>
        </div>
      </div>
    </div>
  );
}

interface FileTreeProps {
  project: Project;
  activeFile: string | null;
  onSelect: (path: string) => void;
  onDelete: (path: string) => void;
  onDeleteFolder: (folder: string) => void;
  onNewFile: (filename: string) => void;
  onNewFolder: (filename: string) => void;
  onMoveFile: (from: string, to: string) => void;
  onMoveFolder: (fromFolder: string, toFolder: string) => void;
  onCopyFile: (from: string, to: string) => void;
  onCopyFolder: (fromFolder: string, toFolder: string) => void;
  onRenameFile: (oldPath: string, newPath: string) => void;
  onRenameFolder: (oldFolder: string, newFolder: string) => void;
}

interface ClipboardItem { path: string; isFolder: boolean; op: 'cut' | 'copy' }

interface CtxMenu { x: number; y: number; path: string }

interface InlineState { mode: 'file' | 'folder'; target: string | null; val: string }

function IconNewFile({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="currentColor">
      <path d="M9 1H4a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1V5L9 1zm0 1.5L11.5 5H9V2.5zM4 14V2h4v4h4v8H4z"/>
      <path d="M7.5 7.5v2H5.5v1h2v2h1v-2h2v-1h-2v-2z"/>
    </svg>
  );
}
function IconNewFolder({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="currentColor">
      <path d="M14.5 3H7.707L6.854 2.146A.5.5 0 0 0 6.5 2h-5a.5.5 0 0 0-.5.5v11a.5.5 0 0 0 .5.5h13a.5.5 0 0 0 .5-.5v-10A.5.5 0 0 0 14.5 3zM14 13H2V3h4.293l.853.854A.5.5 0 0 0 7.5 4H14v9z"/>
      <path d="M8.5 7.5v2H6.5v1h2v2h1v-2h2v-1h-2v-2z"/>
    </svg>
  );
}

function FileTree({ project, activeFile, onSelect, onDelete, onDeleteFolder, onNewFile, onNewFolder, onMoveFile, onMoveFolder, onCopyFile, onCopyFolder, onRenameFile, onRenameFolder }: FileTreeProps) {
  const { theme } = useTheme();
  const L = theme === 'light';
  const [openFolders, setOpenFolders] = useState<Record<string, boolean>>({});
  const [inline,   setInline]  = useState<InlineState | null>(null);
  const [ctxMenu,  setCtxMenu] = useState<CtxMenu | null>(null);
  const [clipboard,  setClipboard]  = useState<ClipboardItem | null>(null);
  const [renaming,   setRenaming]   = useState<{ path: string; isFolder: boolean; val: string } | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const [dragGhost,  setDragGhost]  = useState<{ x: number; y: number; label: string; isFolder: boolean } | null>(null);
  const dragRef      = useRef<{ path: string; isFolder: boolean; startX: number; startY: number; active: boolean } | null>(null);
  const dropRef      = useRef<string | null>(null);
  const inlineRef = useRef<HTMLInputElement>(null);
  const renameRef = useRef<HTMLInputElement>(null);
  const ctxRef    = useRef<HTMLDivElement>(null);

  const grouped: Record<string, string[]> = {};
  for (const path of Object.keys(project.files)) {
    const folder = path.includes('/') ? path.split('/')[0] : '';
    if (!grouped[folder]) grouped[folder] = [];
    grouped[folder].push(path);
  }
  const folderKeys = Object.keys(grouped).filter(f => f !== '').sort();
  const rootFiles  = grouped[''] ?? [];

  useEffect(() => {
    setOpenFolders(prev => {
      const next = { ...prev };
      let changed = false;
      for (const f of folderKeys) {
        if (!(f in next)) { next[f] = true; changed = true; }
      }
      return changed ? next : prev;
    });

  }, [project.files]);

  useEffect(() => {
    if (inline) setTimeout(() => inlineRef.current?.focus(), 30);
  }, [inline?.mode, inline?.target]);

  useEffect(() => {
    if (renaming) setTimeout(() => renameRef.current?.focus(), 30);
  }, [renaming?.path]);

  useEffect(() => {
    if (!ctxMenu) return;
    function handle(e: MouseEvent) {
      if (ctxRef.current && !ctxRef.current.contains(e.target as Node)) setCtxMenu(null);
    }
    document.addEventListener('mousedown', handle);
    return () => document.removeEventListener('mousedown', handle);
  }, [ctxMenu]);

  function openFileInline(targetFolder: string) {
    setCtxMenu(null);
    setInline({ mode: 'file', target: targetFolder, val: targetFolder ? `${targetFolder}/` : '' });
    if (targetFolder) setOpenFolders(prev => ({ ...prev, [targetFolder]: true }));
  }

  function openFolderInline() {
    setCtxMenu(null);
    setInline({ mode: 'folder', target: null, val: '' });
  }

  function commitInline() {
    if (!inline) return;
    const val = inline.val.trim();
    if (val) {
      if (inline.mode === 'file') {
        onNewFile(val);
      } else {

        const name = val.replace(/[/\\]/g, '').trim();
        if (name) onNewFolder(`${name}/main.urego`);
      }
    }
    setInline(null);
  }

  function cancelInline() { setInline(null); }

  function startRename(path: string, isFolder: boolean) {
    setCtxMenu(null);
    const val = isFolder ? path : path.split('/').pop()!;
    setRenaming({ path, isFolder, val });
  }

  function commitRename() {
    if (!renaming) return;
    const val = renaming.val.trim();
    if (!val) { setRenaming(null); return; }
    if (renaming.isFolder) {
      if (val !== renaming.path) onRenameFolder(renaming.path, val);
    } else {
      const dir = renaming.path.includes('/') ? renaming.path.split('/').slice(0, -1).join('/') : '';
      const newPath = dir ? `${dir}/${val}` : val;
      if (newPath !== renaming.path) onRenameFile(renaming.path, newPath);
    }
    setRenaming(null);
  }

  function cancelRename() { setRenaming(null); }

  useEffect(() => {
    function onMove(e: MouseEvent) {
      const d = dragRef.current;
      if (!d) return;
      if (!d.active && Math.hypot(e.clientX - d.startX, e.clientY - d.startY) < 5) return;
      d.active = true;

      const el = document.elementFromPoint(e.clientX, e.clientY);
      const zone = el?.closest('[data-drop-zone]') as HTMLElement | null;
      const target = zone ? (zone.dataset.dropZone ?? null) : null;
      dropRef.current = target;
      setDropTarget(target);
      setDragGhost({ x: e.clientX, y: e.clientY, label: d.isFolder ? d.path : d.path.split('/').pop()!, isFolder: d.isFolder });
      document.body.style.cursor = 'grabbing';
    }
    function onUp() {
      const d = dragRef.current;
      const target = dropRef.current;
      if (d?.active && target !== null) {
        if (d.isFolder) {
          if (d.path !== target) onMoveFolder(d.path, target);
        } else {
          const filename = d.path.split('/').pop()!;
          const to = target ? `${target}/${filename}` : filename;
          if (d.path !== to) onMoveFile(d.path, to);
        }
      }
      dragRef.current  = null;
      dropRef.current  = null;
      setDragGhost(null);
      setDropTarget(null);
      document.body.style.cursor = '';
    }
    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup',   onUp);
    return () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup',   onUp);
    };
  }, []);

  function startDrag(e: React.MouseEvent, path: string, isFolder: boolean) {
    if ((e.target as HTMLElement).tagName === 'INPUT') return;
    e.preventDefault();
    dragRef.current = { path, isFolder, startX: e.clientX, startY: e.clientY, active: false };
  }

  function cutItem(path: string, isFolder: boolean) {
    setClipboard({ path, isFolder, op: 'cut' });
    setCtxMenu(null);
  }

  function copyItem(path: string, isFolder: boolean) {
    setClipboard({ path, isFolder, op: 'copy' });
    setCtxMenu(null);
  }

  function pasteInto(targetFolder: string) {
    if (!clipboard) return;
    setCtxMenu(null);
    const { path, isFolder, op } = clipboard;
    if (isFolder) {
      if (op === 'cut') { onMoveFolder(path, targetFolder); setClipboard(null); }
      else              { onCopyFolder(path, targetFolder); }
    } else {
      const filename = path.split('/').pop()!;
      const to = targetFolder ? `${targetFolder}/${filename}` : filename;
      if (op === 'cut') { onMoveFile(path, to); setClipboard(null); }
      else              { onCopyFile(path, to); }
    }
  }

  function InlineRow({ indented }: { indented: boolean }) {
    if (!inline) return null;
    return (
      <div className={`flex items-center gap-1.5 py-[3px] pr-2 border-l-2 border-blue-500 bg-blue-600/10 ${indented ? 'pl-6' : 'pl-3'}`}>
        <span className="text-[10px] shrink-0 text-gray-400">
          {inline.mode === 'file' ? '📄' : '📁'}
        </span>
        <input
          ref={inlineRef}
          value={inline.val}
          onChange={e => setInline(prev => prev ? { ...prev, val: e.target.value } : null)}
          onKeyDown={e => {
            if (e.key === 'Enter')  { e.preventDefault(); commitInline(); }
            if (e.key === 'Escape') { e.preventDefault(); cancelInline(); }
          }}
          onBlur={cancelInline}
          placeholder={
            inline.mode === 'folder' ? 'folder-name'
              : inline.target        ? `${inline.target}/filename`
              : 'filename.urego'
          }
          className="flex-1 min-w-0 bg-gray-800 border border-blue-500 rounded px-1.5 py-0.5 text-[11px] text-white placeholder-gray-600 focus:outline-none"
        />
        <span className="text-[9px] text-gray-600 shrink-0">↵</span>
      </div>
    );
  }

  return (
    <div className={`w-48 border-r flex flex-col text-xs select-none shrink-0 ${L ? 'bg-gray-50 border-gray-300' : 'bg-gray-900 border-gray-700'}`}>

      {}
      <div className={`group flex items-center gap-0.5 px-2 border-b h-8 shrink-0 ${L ? 'border-gray-300' : 'border-gray-700'}`}>
        <span className={`uppercase tracking-wider text-[10px] font-semibold truncate flex-1 pl-1 ${L ? 'text-gray-600' : 'text-gray-400'}`}>
          {project.name}
        </span>
        <div className="opacity-0 group-hover:opacity-100 flex items-center transition-opacity shrink-0">
          <button onClick={() => openFileInline('')}  className={`p-1 rounded ${L ? 'text-gray-500 hover:text-gray-900 hover:bg-gray-200' : 'text-gray-400 hover:text-white hover:bg-gray-700'}`} title="New File"><IconNewFile /></button>
          <button onClick={openFolderInline}           className={`p-1 rounded ${L ? 'text-gray-500 hover:text-gray-900 hover:bg-gray-200' : 'text-gray-400 hover:text-white hover:bg-gray-700'}`} title="New Folder"><IconNewFolder /></button>
        </div>
      </div>

      {}
      <div
        className="flex-1 overflow-y-auto pb-2"
        data-drop-zone=""
      >
        {}
        {inline?.mode === 'folder' && InlineRow({ indented: false })}

        {}
        {folderKeys.map(folder => {
          const isOpen = openFolders[folder] !== false;
          const isDrop = dropTarget === folder && dragRef.current?.path !== folder;

          return (
            <div
              key={folder}
              data-drop-zone={folder}
            >
              {}
              <div
                role="button"
                onMouseDown={e => startDrag(e, folder, true)}
                onClick={() => { if (!dragGhost) setOpenFolders(prev => ({ ...prev, [folder]: !isOpen })); }}
                onContextMenu={e => { e.preventDefault(); setCtxMenu({ x: e.clientX, y: e.clientY, path: `${folder}/` }); }}
                className={`flex items-center gap-1.5 px-2 py-[4px] cursor-grab transition-colors ${
                  isDrop ? 'bg-blue-500/20 text-blue-200 ring-1 ring-blue-400/50' : L ? 'text-gray-700 hover:bg-gray-200' : 'text-gray-300 hover:bg-gray-700/50'
                } ${clipboard?.path === folder && clipboard.isFolder && clipboard.op === 'cut' ? 'opacity-40' : ''}`}
              >
                {}
                <svg
                  width="9" height="9" viewBox="0 0 9 9" fill="currentColor"
                  className={`shrink-0 text-gray-500 transition-transform duration-150 ${isOpen ? 'rotate-90' : 'rotate-0'}`}
                >
                  <path d="M2.5 1.5l4 3-4 3z"/>
                </svg>
                {}
                <svg width="13" height="13" viewBox="0 0 16 16" fill="currentColor"
                  className={`shrink-0 transition-colors ${isDrop ? 'text-blue-400' : 'text-yellow-400/80'}`}
                >
                  <path d="M14.5 3H7.707L6.854 2.146A.5.5 0 0 0 6.5 2h-5a.5.5 0 0 0-.5.5v11a.5.5 0 0 0 .5.5h13a.5.5 0 0 0 .5-.5v-10A.5.5 0 0 0 14.5 3zM14 13H2V3h4.293l.853.854A.5.5 0 0 0 7.5 4H14v9z"/>
                </svg>
                {renaming?.path === folder && renaming.isFolder ? (
                  <input
                    ref={renameRef}
                    value={renaming.val}
                    onChange={e => setRenaming(prev => prev ? { ...prev, val: e.target.value } : null)}
                    onKeyDown={e => {
                      if (e.key === 'Enter')  { e.preventDefault(); commitRename(); }
                      if (e.key === 'Escape') { e.preventDefault(); cancelRename(); }
                    }}
                    onBlur={cancelRename}
                    onClick={e => e.stopPropagation()}
                    className="flex-1 min-w-0 bg-gray-800 border border-blue-500 rounded px-1 py-0 text-[11px] text-white focus:outline-none"
                  />
                ) : (
                  <span className="truncate text-[11px] flex-1">{folder}</span>
                )}
                {isDrop && <span className="shrink-0 text-[9px] text-blue-400 bg-blue-900/50 rounded px-1">drop</span>}
              </div>

              {}
              {isOpen && (
                <>
                  {}
                  {inline?.mode === 'file' && inline.target === folder && InlineRow({ indented: true })}

                  {grouped[folder]?.map(path => {
                    const label = path.split('/').pop()!;
                    const isActive = path === activeFile;
                    return (
                      <div
                        key={path}
                        onMouseDown={e => startDrag(e, path, false)}
                        onClick={() => { if (!dragGhost) onSelect(path); }}
                        onContextMenu={e => { e.preventDefault(); e.stopPropagation(); setCtxMenu({ x: e.clientX, y: e.clientY, path }); }}
                        className={`flex items-center gap-1.5 pl-6 py-[3px] pr-2 cursor-grab transition-colors ${
                          isActive ? 'bg-blue-600/25 text-blue-300' : L ? 'text-gray-700 hover:bg-gray-200' : 'text-gray-300 hover:bg-gray-700/40'
                        } ${clipboard?.path === path && clipboard.op === 'cut' ? 'opacity-40' : ''}`}
                        title={path}
                      >
                        <span className="text-[11px] shrink-0">{getFileIcon(label)}</span>
                        {renaming?.path === path && !renaming.isFolder ? (
                          <input
                            ref={renameRef}
                            value={renaming.val}
                            onChange={e => setRenaming(prev => prev ? { ...prev, val: e.target.value } : null)}
                            onKeyDown={e => {
                              if (e.key === 'Enter')  { e.preventDefault(); commitRename(); }
                              if (e.key === 'Escape') { e.preventDefault(); cancelRename(); }
                            }}
                            onBlur={cancelRename}
                            onClick={e => e.stopPropagation()}
                            className="flex-1 min-w-0 bg-gray-800 border border-blue-500 rounded px-1 py-0 text-[11px] text-white focus:outline-none"
                          />
                        ) : (
                          <span className="truncate flex-1 text-[11px]">{label}</span>
                        )}
                      </div>
                    );
                  })}
                </>
              )}
            </div>
          );
        })}

        {}
        {(rootFiles.length > 0 || (inline?.mode === 'file' && inline.target === '')) && (
          <div className={dropTarget === '' && dragRef.current ? 'bg-blue-600/10 rounded mx-0.5' : ''}>
            {inline?.mode === 'file' && inline.target === '' && InlineRow({ indented: false })}
            {rootFiles.map(path => {
              const isActive = path === activeFile;
              return (
                <div
                  key={path}
                  onMouseDown={e => startDrag(e, path, false)}
                  onClick={() => { if (!dragGhost) onSelect(path); }}
                  onContextMenu={e => { e.preventDefault(); e.stopPropagation(); setCtxMenu({ x: e.clientX, y: e.clientY, path }); }}
                  className={`flex items-center gap-1.5 pl-3 py-[3px] pr-2 cursor-grab transition-colors ${
                    isActive ? 'bg-blue-600/25 text-blue-300' : L ? 'text-gray-700 hover:bg-gray-200' : 'text-gray-300 hover:bg-gray-700/40'
                  } ${clipboard?.path === path && clipboard.op === 'cut' ? 'opacity-40' : ''}`}
                  title={path}
                >
                  <span className="text-[11px] shrink-0">{getFileIcon(path)}</span>
                  {renaming?.path === path && !renaming.isFolder ? (
                    <input
                      ref={renameRef}
                      value={renaming.val}
                      onChange={e => setRenaming(prev => prev ? { ...prev, val: e.target.value } : null)}
                      onKeyDown={e => {
                        if (e.key === 'Enter')  { e.preventDefault(); commitRename(); }
                        if (e.key === 'Escape') { e.preventDefault(); cancelRename(); }
                      }}
                      onBlur={cancelRename}
                      onClick={e => e.stopPropagation()}
                      className="flex-1 min-w-0 bg-gray-800 border border-blue-500 rounded px-1 py-0 text-[11px] text-white focus:outline-none"
                    />
                  ) : (
                    <span className="truncate flex-1 text-[11px]">{path}</span>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {}
      {dragGhost && (
        <div
          style={{ position: 'fixed', left: dragGhost.x + 14, top: dragGhost.y + 4, pointerEvents: 'none', zIndex: 9999 }}
          className="flex items-center gap-1.5 bg-gray-700 border border-blue-500 rounded px-2 py-1 text-[11px] text-white shadow-xl opacity-90"
        >
          <span>{dragGhost.isFolder ? '📁' : '📄'}</span>
          <span>{dragGhost.label}</span>
        </div>
      )}

      {}
      {ctxMenu && (
        <div
          ref={ctxRef}
          className="fixed z-50 bg-gray-800 border border-gray-600 rounded-lg shadow-2xl py-1 min-w-[172px] text-xs"
          style={{ top: ctxMenu.y, left: ctxMenu.x }}
        >
          {}
          {!ctxMenu.path.endsWith('/') && (
            <>
              <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                onClick={() => { onSelect(ctxMenu.path); setCtxMenu(null); }}>
                <span>📄</span> Open
              </button>
              <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                onClick={() => startRename(ctxMenu.path, false)}>
                <span>✏️</span> Rename
              </button>
              <div className="my-1 border-t border-gray-700" />
              <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                onClick={() => cutItem(ctxMenu.path, false)}>
                <span>✂️</span> Cut
              </button>
              <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                onClick={() => copyItem(ctxMenu.path, false)}>
                <span>📋</span> Copy
              </button>
              {clipboard && (
                <button className="w-full text-left px-3 py-1.5 text-blue-300 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => {
                    const dir = ctxMenu.path.includes('/') ? ctxMenu.path.split('/').slice(0, -1).join('/') : '';
                    pasteInto(dir);
                  }}>
                  <span>📌</span> Paste Here
                </button>
              )}
              <div className="my-1 border-t border-gray-700" />
              <button className="w-full text-left px-3 py-1.5 text-red-400 hover:bg-gray-700 flex items-center gap-2.5"
                onClick={() => { onDelete(ctxMenu.path); setCtxMenu(null); }}>
                <span>🗑️</span> Delete
              </button>
            </>
          )}

          {}
          {ctxMenu.path.endsWith('/') && (() => {
            const f = ctxMenu.path.slice(0, -1);
            const isOpen = openFolders[f] !== false;
            return (
              <>
                <div className="px-3 py-1.5 text-[10px] text-gray-500 font-semibold uppercase tracking-wider border-b border-gray-700 flex items-center gap-1.5">
                  <svg width="11" height="11" viewBox="0 0 16 16" fill="currentColor" className="text-yellow-400/70">
                    <path d="M14.5 3H7.707L6.854 2.146A.5.5 0 0 0 6.5 2h-5a.5.5 0 0 0-.5.5v11a.5.5 0 0 0 .5.5h13a.5.5 0 0 0 .5-.5v-10A.5.5 0 0 0 14.5 3zM14 13H2V3h4.293l.853.854A.5.5 0 0 0 7.5 4H14v9z"/>
                  </svg>
                  {f}
                </div>
                <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => openFileInline(f)}>
                  <IconNewFile size={12} /> New File Here
                </button>
                <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={openFolderInline}>
                  <IconNewFolder size={12} /> New Folder Here
                </button>
                <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => startRename(f, true)}>
                  <span>✏️</span> Rename Folder
                </button>
                <div className="my-1 border-t border-gray-700" />
                <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => cutItem(f, true)}>
                  <span>✂️</span> Cut Folder
                </button>
                <button className="w-full text-left px-3 py-1.5 text-gray-200 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => copyItem(f, true)}>
                  <span>📋</span> Copy Folder
                </button>
                {clipboard && (
                  <button className="w-full text-left px-3 py-1.5 text-blue-300 hover:bg-gray-700 flex items-center gap-2.5"
                    onClick={() => pasteInto(f)}>
                    <span>📌</span> Paste Into Folder
                  </button>
                )}
                <div className="my-1 border-t border-gray-700" />
                <button
                  className="w-full text-left px-3 py-1.5 text-gray-400 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => { setOpenFolders(prev => ({ ...prev, [f]: !isOpen })); setCtxMenu(null); }}
                >
                  <svg width="9" height="9" viewBox="0 0 9 9" fill="currentColor" className={`transition-transform ${isOpen ? 'rotate-90' : ''}`}>
                    <path d="M2.5 1.5l4 3-4 3z"/>
                  </svg>
                  {isOpen ? 'Collapse Folder' : 'Expand Folder'}
                </button>
                <div className="my-1 border-t border-gray-700" />
                <button
                  className="w-full text-left px-3 py-1.5 text-red-400 hover:bg-gray-700 flex items-center gap-2.5"
                  onClick={() => { onDeleteFolder(f); setCtxMenu(null); }}
                >
                  <span>🗑️</span> Delete Folder
                </button>
              </>
            );
          })()}
        </div>
      )}
    </div>
  );
}

function utf8Hex(s: string): string {
  return Array.from(new TextEncoder().encode(s)).map(b => b.toString(16).padStart(2, '0')).join('');
}

function u64Hex(n: bigint): string {
  if (n < 0n || n > 0xffffffffffffffffn) throw new Error('Numbers must be whole and between 0 and 18446744073709551615');
  let v = n;
  let out = '';
  for (let i = 0; i < 8; i++) { out += Number(v & 0xffn).toString(16).padStart(2, '0'); v >>= 8n; }
  return out;
}

function bridgeArgsHex(args: unknown): string {
  if (args === undefined || args === null || args === '') return '';
  if (typeof args === 'string') return utf8Hex(args);
  if (typeof args === 'number' || typeof args === 'bigint') return u64Hex(BigInt(args));
  if (Array.isArray(args)) return args.map(a => u64Hex(BigInt(a))).join('');
  if (typeof args === 'object' && typeof (args as { hex?: unknown }).hex === 'string') {
    return (args as { hex: string }).hex.replace(/^0x/i, '');
  }
  throw new Error('Arguments must be text, a number, a list of numbers, or { hex: "…" }');
}

function describeBridgeArgs(args: unknown): string {
  if (args === undefined || args === null || args === '') return '';
  if (typeof args === 'string') return args.length > 300 ? args.slice(0, 300) + '…' : args;
  if (Array.isArray(args)) return args.join(', ');
  if (typeof args === 'object') return 'hex ' + String((args as { hex?: string }).hex ?? '');
  return String(args);
}

function u64FromBytes(bytes: number[]): string {
  let n = 0n;
  for (let i = Math.min(bytes.length, 8) - 1; i >= 0; i--) n = (n << 8n) | BigInt(bytes[i]);
  return n.toString();
}

function plainError(err: unknown): string {
  const msg = String((err as { message?: string })?.message ?? err);
  return msg.replace(/^(Wallet error|Invalid input|Resource not found): /, '');
}

function withEgoBridge(html: string, contract: string): string {
  const safe = JSON.stringify(contract.replace(/[^0-9a-zA-Z]/g, ''));
  const script =
    `<script>(function(){var seq=0,waiting={};` +
    `window.addEventListener('message',function(e){var m=e.data;if(!m||m.egoBridge!=='reply'||!waiting[m.id])return;` +
    `var w=waiting[m.id];delete waiting[m.id];if(m.ok)w.resolve(m.result);else w.reject(new Error(m.error));});` +
    `function ask(method,params){return new Promise(function(resolve,reject){var id=++seq;waiting[id]={resolve:resolve,reject:reject};` +
    `parent.postMessage({egoBridge:'ask',id:id,method:method,params:params||{}},'*');});}` +
    `window.ego={contract:${safe},` +
    `account:function(){return ask('account');},` +
    `read:function(fn,args){return ask('read',{entrypoint:fn,args:args});},` +
    `send:function(fn,args){return ask('send',{entrypoint:fn,args:args});},` +
    `activity:function(limit){return ask('activity',{limit:limit});},` +
    `state:function(key,prefix){return ask('state',{key:key,prefix:prefix});}};})();</script>`;
  const head = html.match(/<head[^>]*>/i);
  if (head && head.index !== undefined) {
    const at = head.index + head[0].length;
    return html.slice(0, at) + script + html.slice(at);
  }
  return script + html;
}

interface PendingSend {
  entrypoint: string;
  args: string;
  decide: (ok: boolean) => void;
}

const SITE_TEXT_FILE = /\.(html?|css|js|mjs|json|svg|txt|xml)$/i;

function siteMime(path: string): string {
  const ext = (path.split('.').pop() || '').toLowerCase();
  const map: Record<string, string> = {
    html: 'text/html', htm: 'text/html', css: 'text/css', js: 'application/javascript', mjs: 'application/javascript',
    json: 'application/json', svg: 'image/svg+xml', txt: 'text/plain', xml: 'application/xml',
  };
  return map[ext] ?? 'text/plain';
}

function siteFilesFrom(files: Record<string, ProjectFile>): { path: string; content: string }[] {
  const web = Object.entries(files).filter(([p]) => SITE_TEXT_FILE.test(p) && !/(^|\/)ego-app\.json$/i.test(p));
  const front = web.filter(([p]) => p.startsWith('frontend/'));
  const chosen = front.length ? front.map(([p, f]) => [p.slice('frontend/'.length), f] as const) : web;
  const out = chosen.map(([p, f]) => ({ path: '/' + p.replace(/^\/+/, ''), content: f.content }));
  if (!out.some(f => f.path === '/index.html')) {
    const first = out.find(f => /\.html?$/i.test(f.path));
    if (first) out.push({ path: '/index.html', content: first.content });
  }
  return out;
}

function PublishEoCard({ files, projectName, contract }: { files: Record<string, ProjectFile>; projectName: string; contract: string }) {
  const [names, setNames] = useState<string[]>([]);
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [published, setPublished] = useState('');

  useEffect(() => {
    invoke<{ name: string }[]>('my_eo_names')
      .then(list => {
        const n = list.map(r => r.name).sort();
        setNames(n);
        setName(cur => cur || n[0] || '');
      })
      .catch(() => {});
  }, []);

  const pages = siteFilesFrom(files);
  const addr = contract.trim().toLowerCase();
  const contractOk = /^[0-9a-f]{40}$/.test(addr) || (new RegExp(`^${addrPrefix()}[0-9a-z]+$`).test(addr) && addr.length <= 100);
  const clean = name.trim().toLowerCase().replace(/\.eo$/, '');
  const nameOk = /^[a-z0-9](?:[a-z0-9-]{1,61})[a-z0-9]$/.test(clean);
  const owned = names.includes(clean);

  async function publish() {
    setBusy(true);
    setMsg(null);
    try {
      await invoke('deploy_site_begin', { name: clean });
      const app = { path: '/ego-app.json', content: JSON.stringify({ contract: addr, name: projectName, made_with: 'Ego dApp IDE' }, null, 2) + '\n' };
      const finalized: { path: string; cid: string; mime_type: string; size: number }[] = [];
      for (const f of [...pages, app]) {
        const r = await invoke<{ cid: string; size: number }>('deploy_site_text', { name: clean, path: f.path, content: f.content });
        finalized.push({ path: f.path, cid: r.cid, mime_type: siteMime(f.path), size: r.size });
      }
      await invoke('finalize_deploy', { name: clean, files: finalized });
      setPublished(clean);
      setMsg({ ok: true, text: `Published ${finalized.length} files to ${clean}.eo, linked to contract ${addr.slice(0, 8)}…${addr.slice(-6)}.` });
    } catch (e) {
      setMsg({ ok: false, text: plainError(e) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mt-4 p-3 bg-gray-900/60 border border-gray-700 rounded-lg space-y-2">
      <div className="text-xs font-semibold text-gray-200">Publish as .eo site</div>
      <div className="text-[11px] text-gray-400">
        Puts this project's page on the Ego network. Anyone can open it in Ego Browser, and it talks to your contract through the same window.ego calls as the Preview.
      </div>
      <input
        list="ide-eo-names"
        value={name}
        onChange={e => setName(e.target.value.replace(/\s/g, '').toLowerCase())}
        placeholder="myapp"
        className="w-full bg-gray-900 text-white text-xs font-mono px-2 py-1.5 rounded border border-gray-600 focus:outline-none focus:border-blue-500"
      />
      <datalist id="ide-eo-names">
        {names.map(n => <option key={n} value={n} />)}
      </datalist>
      <div className="text-[10px] text-gray-500">
        {pages.length} page file{pages.length !== 1 ? 's' : ''}
        {contractOk ? ` · contract ${addr.slice(0, 8)}…${addr.slice(-6)}` : ''}
      </div>
      {!contractOk && <div className="text-[11px] text-yellow-300">Deploy the contract first, or paste its address above the Preview.</div>}
      {pages.length === 0 && <div className="text-[11px] text-yellow-300">Add an .html file to the project.</div>}
      {nameOk && !owned && (
        <div className="text-[11px] text-yellow-300">
          You don't own {clean}.eo yet. It will open on this computer only until you register it in Hosting.
        </div>
      )}
      <button
        onClick={publish}
        disabled={busy || !contractOk || !nameOk || pages.length === 0}
        className="w-full py-2 bg-lime-600 hover:bg-lime-500 disabled:bg-gray-700 disabled:text-gray-400 text-white rounded-lg text-xs font-semibold transition-colors"
      >
        {busy ? 'Publishing…' : nameOk ? `Publish to ${clean}.eo` : 'Type a .eo name'}
      </button>
      {msg && <div className={`text-[11px] ${msg.ok ? 'text-green-300' : 'text-red-300'}`}>{msg.text}</div>}
      {published && (
        <button
          onClick={() => invoke('open_ego_browser', { address: `${published}.eo` }).catch(e => setMsg({ ok: false, text: plainError(e) }))}
          className="w-full py-1.5 bg-gray-700 hover:bg-gray-600 text-white rounded-lg text-xs"
        >
          Open {published}.eo in Ego Browser
        </button>
      )}
    </div>
  );
}

interface RightPanelProps {
  tab: RightTab;
  onTabChange: (t: RightTab) => void;
  compiling: boolean;
  compileResult: CompileResult | null;
  deployResult: DeployResult | null;
  deployLive: boolean;
  dryRunResult: DryRunResult | null;
  previewContract: string;
  onPreviewContractChange: (v: string) => void;
  deploying: boolean;
  deployNetwork: DeployNetwork;
  nodeUrl: string;
  initArgs: string;
  activeFile: string | null;
  currentContent: string;
  onCompile: () => void;
  onDeploy: () => void;
  onDryRun: () => void;
  onNetworkChange: (n: DeployNetwork) => void;
  onNodeUrlChange: (v: string) => void;
  onInitArgsChange: (v: string) => void;
  onNavigate: (path: string, state?: any) => void;
  projectFiles: Record<string, ProjectFile>;
  projectName: string;
}

const TESTNET_RPC = 'https://rpc.egoblockchain.com';

function RightPanel({
  tab, onTabChange, compiling, compileResult, deployResult, deployLive, dryRunResult,
  previewContract, onPreviewContractChange, deploying,
  deployNetwork, nodeUrl, initArgs, activeFile, currentContent, projectFiles, projectName,
  onCompile, onDeploy, onDryRun, onNetworkChange, onNodeUrlChange, onInitArgsChange, onNavigate,
}: RightPanelProps) {
  const { theme } = useTheme();
  const { wallet } = useWallet();
  const L = theme === 'light';
  const previewFrame = useRef<HTMLIFrameElement>(null);
  const [pendingSend, setPendingSend] = useState<PendingSend | null>(null);

  useEffect(() => {
    const contract = previewContract.trim();

    async function answer(method: string, params: Record<string, unknown>): Promise<unknown> {
      if (method === 'account') return wallet?.address ?? '';
      if (!contract) throw new Error('No contract yet. Deploy one, or paste its address above the preview.');
      const entrypoint = String(params.entrypoint ?? '');
      if (method === 'read') {
        const r = await invoke<{ success: boolean; return_val: number[]; error: string | null }>('query_contract', {
          args: { contract_addr: contract, entrypoint, args_hex: bridgeArgsHex(params.args) },
        });
        if (!r.success) throw new Error(r.error ?? 'The read failed');
        return {
          value: u64FromBytes(r.return_val),
          raw: r.return_val.map(b => b.toString(16).padStart(2, '0')).join(''),
        };
      }
      if (method === 'send') {
        const argsHex = bridgeArgsHex(params.args);
        const ok = await new Promise<boolean>(decide =>
          setPendingSend({ entrypoint, args: describeBridgeArgs(params.args), decide }));
        if (!ok) throw new Error('You declined the transaction');
        const r = await invoke<{ tx_hash: string }>('call_contract', {
          args: { contract_addr: contract, entrypoint, args_hex: argsHex },
        });
        return { txHash: r.tx_hash, status: 'pending' };
      }
      if (method === 'activity') {
        const limit = Math.min(Math.max(Number(params.limit ?? 50) || 50, 1), 1000);
        return await invoke('get_contract_activity', { contractAddr: contract, limit });
      }
      if (method === 'state') {
        return await invoke('get_contract_state', {
          contractAddr: contract,
          prefix: String(params.prefix ?? ''),
          key: String(params.key ?? ''),
        });
      }
      throw new Error(`Unknown request: ${method}`);
    }

    function onMessage(e: MessageEvent) {
      const frame = previewFrame.current;
      const m = e.data;
      if (!frame || e.source !== frame.contentWindow || !m || m.egoBridge !== 'ask') return;
      const reply = (payload: Record<string, unknown>) =>
        frame.contentWindow?.postMessage({ egoBridge: 'reply', id: m.id, ...payload }, '*');
      answer(String(m.method), (m.params ?? {}) as Record<string, unknown>)
        .then(result => reply({ ok: true, result }))
        .catch(err => reply({ ok: false, error: plainError(err) }));
    }

    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [previewContract, wallet?.address]);
  const tabs: { key: RightTab; label: string }[] = [
    { key: 'build', label: 'Build' },
    { key: 'deploy', label: 'Deploy' },
    { key: 'abi', label: 'ABI' },
    { key: 'preview', label: 'Preview' },
  ];

  const abiFunctions = currentContent ? extractABI(currentContent) : [];
  const isHtml = activeFile?.endsWith('.html') ?? false;

  const copyToClipboard = (text: string) => {
    navigator.clipboard.writeText(text).catch(() => {});
  };

  return (
    <div className={`w-72 border-l flex flex-col shrink-0 ${L ? 'bg-gray-100 border-gray-300' : 'bg-gray-800 border-gray-700'}`}>
      {}
      <div className={`flex border-b shrink-0 ${L ? 'border-gray-300' : 'border-gray-700'}`}>
        {tabs.map((t) => (
          <button
            key={t.key}
            onClick={() => onTabChange(t.key)}
            className={`flex-1 py-2 text-xs font-medium transition-colors ${
              tab === t.key
                ? L ? 'text-gray-900 border-b-2 border-blue-500 bg-white' : 'text-white border-b-2 border-blue-500 bg-gray-750'
                : L ? 'text-gray-500 hover:text-gray-800' : 'text-gray-400 hover:text-gray-200'
            }`}
          >
            {t.label}
          </button>
        ))}
      </div>

      <div className={`flex-1 min-h-0 ${tab === 'preview' ? 'overflow-hidden p-0' : 'overflow-y-auto p-3'}`}>
        {}
        {tab === 'build' && (
          <div className="space-y-4">
            <button
              onClick={onCompile}
              disabled={compiling}
              className="w-full py-3 bg-blue-600 hover:bg-blue-500 disabled:bg-gray-600 text-white rounded-lg font-semibold text-sm flex items-center justify-center gap-2 transition-colors"
            >
              {compiling ? (
                <>
                  <span className="animate-spin">⚙️</span>
                  Compiling...
                </>
              ) : (
                '🔨 Compile'
              )}
            </button>

            {compileResult && (
              <div
                className={`rounded-lg p-3 text-sm ${
                  compileResult.success
                    ? 'bg-green-900/30 border border-green-700 text-green-300'
                    : 'bg-red-900/30 border border-red-700 text-red-300'
                }`}
              >
                {compileResult.success ? (
                  <div className="space-y-1">
                    <div className="font-semibold">✓ Compile success</div>
                    <div className="text-xs">
                      WASM: {((compileResult.size ?? 0) / 1024).toFixed(1)} KB
                    </div>
                    <div className="text-xs text-gray-400">RU estimate: ~50,000</div>
                  </div>
                ) : (
                  <div className="space-y-1">
                    <div className="font-semibold">✗ Compile failed</div>
                    <div className="text-xs font-mono break-all">{compileResult.error}</div>
                  </div>
                )}
              </div>
            )}

            {!compileResult && (
              <div className="text-xs text-gray-500 text-center py-4">
                Open a .urego file and click Compile
              </div>
            )}
          </div>
        )}

        {}
        {tab === 'deploy' && (
          <div className="space-y-3">
            {}
            <div>
              <div className="text-xs text-gray-400 font-semibold uppercase tracking-wider mb-1.5">Network</div>
              <div className="flex rounded-lg overflow-hidden border border-gray-600">
                <button
                  onClick={() => onNetworkChange('testnet')}
                  className={`flex-1 py-2 text-xs font-semibold transition-colors ${
                    deployNetwork === 'testnet'
                      ? 'bg-green-700/60 text-green-200 border-r border-green-600'
                      : 'bg-gray-700/40 text-gray-400 hover:text-gray-200 border-r border-gray-600'
                  }`}
                >
                  🧪 Testnet
                </button>
                <button
                  disabled
                  title="Mainnet is not live yet"
                  className="flex-1 py-2 text-xs font-semibold bg-gray-700/40 text-gray-600 cursor-not-allowed"
                >
                  🌐 Mainnet (not live yet)
                </button>
              </div>
            </div>

            {}
            <div className="bg-green-900/20 border border-green-700/50 rounded-lg px-3 py-2 space-y-0.5">
              <div className="text-xs text-green-400 font-semibold">Testnet</div>
              <div className="text-[11px] text-green-600">
                Deploy fee about 0.8 EGOC in testnet coins (stakers pay a tiny fraction). init() runs here first as a free check, so a contract that fails never costs the fee.
              </div>
              <div className="text-[10px] text-gray-500 font-mono mt-0.5">{TESTNET_RPC}</div>
            </div>

            {}
            <div className={`text-xs rounded px-2 py-1.5 ${compileResult?.success ? 'text-green-400 bg-green-900/20' : 'text-gray-500 bg-gray-700/30'}`}>
              {compileResult?.success
                ? `✓ WASM ready — ${((compileResult.size ?? 0) / 1024).toFixed(1)} KB`
                : '⚙ Compile first before deploying'}
            </div>

            {}
            {deployNetwork === 'mainnet' && (
              <div>
                <label className="text-xs text-gray-400 block mb-1">Node URL</label>
                <input
                  value={nodeUrl}
                  onChange={(e) => onNodeUrlChange(e.target.value)}
                  className="w-full bg-gray-700 text-white text-xs px-2 py-1.5 rounded border border-gray-600 focus:outline-none focus:border-blue-500"
                />
              </div>
            )}

            {}
            <div>
              <label className="text-xs text-gray-400 block mb-1">Init Args <span className="text-gray-600">(optional)</span></label>
              <input
                value={initArgs}
                onChange={(e) => onInitArgsChange(e.target.value)}
                placeholder="e.g. 1000000  or  0x40420f00…"
                className="w-full bg-gray-700 text-white text-xs px-2 py-1.5 rounded border border-gray-600 focus:outline-none focus:border-blue-500"
              />
            </div>

            {}
            <button
              onClick={onDryRun}
              disabled={!compileResult?.success}
              className="w-full py-2 bg-gray-700 hover:bg-gray-600 disabled:bg-gray-700/40 disabled:text-gray-600 text-gray-300 rounded-lg text-xs font-medium flex items-center justify-center gap-2 transition-colors border border-gray-600"
            >
              🔬 Dry Run <span className="text-gray-500">(runs init() here, sends nothing)</span>
            </button>

            {}
            <button
              onClick={onDeploy}
              disabled={deploying || !compileResult?.success}
              className={`w-full py-3 disabled:bg-gray-600 text-white rounded-lg font-semibold text-sm flex items-center justify-center gap-2 transition-colors ${
                deployNetwork === 'testnet'
                  ? 'bg-green-700 hover:bg-green-600'
                  : 'bg-purple-600 hover:bg-purple-500'
              }`}
            >
              {deploying ? (
                <><span className="animate-spin">🚀</span> Deploying...</>
              ) : (
                '🧪 Deploy to Testnet'
              )}
            </button>

            {}
            {dryRunResult && (
              <div className="bg-blue-900/20 border border-blue-700/50 rounded-lg p-3 space-y-1">
                <div className="text-xs text-blue-400 font-semibold">🔬 Dry run: init() succeeded</div>
                <div className="text-[11px] text-gray-400">
                  {dryRunResult.already_deployed
                    ? 'You already deployed this exact code. It lives at:'
                    : 'If you deploy, the contract will live at:'}
                </div>
                <button
                  onClick={() => copyToClipboard(dryRunResult.contract_address)}
                  className="w-full text-left font-mono text-xs bg-gray-900 rounded px-2 py-1 text-blue-300 hover:bg-gray-700 transition-colors break-all"
                  title="Click to copy"
                >
                  {dryRunResult.contract_address}
                </button>
                <div className="text-[10px] text-gray-500">
                  {dryRunResult.ru_used.toLocaleString()} RU · nothing sent · click to copy
                </div>
              </div>
            )}

            {}
            {deployResult && (
              <div className="border rounded-xl p-3 space-y-3 bg-green-900/20 border-green-700/60">
                <div className="flex items-center gap-2">
                  <div className="text-xs font-semibold text-green-400">
                    {deployLive ? '✓ Live on chain' : 'Deploy sent, waiting for its block…'}
                  </div>
                  <span className="text-[10px] font-bold px-1.5 py-0.5 rounded bg-green-800/60 text-green-300 border border-green-700/50">TESTNET</span>
                </div>
                {!deployLive && (
                  <div className="text-[10px] text-gray-400">
                    Every node runs init() once the block is final, usually within a minute.
                  </div>
                )}

                {/* Address */}
                <div>
                  <div className="text-[10px] text-gray-400 mb-1">Contract Address</div>
                  <button
                    onClick={() => copyToClipboard(deployResult.contract_address)}
                    className="w-full text-left font-mono text-xs bg-gray-900 rounded-lg px-2 py-1.5 text-green-300 hover:bg-gray-700 transition-colors break-all"
                    title="Click to copy"
                  >
                    {deployResult.contract_address}
                  </button>
                  <div className="text-[10px] text-gray-600 mt-0.5">Click address to copy</div>
                </div>

                {/* What can I do now? */}
                <div className="border-t border-gray-700/50 pt-2 space-y-1.5">
                  <div className="text-[10px] text-gray-400 font-semibold uppercase tracking-wide">What's next?</div>

                  <button
                    onClick={() => onNavigate('/contracts', { address: deployResult.contract_address, abi: abiFunctions })}
                    className="w-full flex items-center gap-2 px-2.5 py-2 rounded-lg bg-blue-600/20 hover:bg-blue-600/40 border border-blue-600/40 transition text-left"
                  >
                    <span className="text-sm">⚡</span>
                    <div>
                      <div className="text-xs font-semibold text-blue-300">Interact with Contract</div>
                      <div className="text-[10px] text-gray-400">Call functions, read state</div>
                    </div>
                    <span className="ml-auto text-blue-400 text-xs">→</span>
                  </button>

                  <button
                    onClick={() => onNavigate('/explorer', { search: deployResult.contract_address })}
                    className="w-full flex items-center gap-2 px-2.5 py-2 rounded-lg bg-gray-700/40 hover:bg-gray-700/70 border border-gray-600/40 transition text-left"
                  >
                    <span className="text-sm">🔍</span>
                    <div>
                      <div className="text-xs font-semibold text-gray-200">View in Explorer</div>
                      <div className="text-[10px] text-gray-400">See transactions & events</div>
                    </div>
                    <span className="ml-auto text-gray-400 text-xs">→</span>
                  </button>

                  {abiFunctions.length > 0 && (
                    <div className="mt-1">
                      <div className="text-[10px] text-gray-500 mb-1">Available functions:</div>
                      <div className="space-y-0.5 max-h-28 overflow-y-auto">
                        {abiFunctions.map((fn, i) => (
                          <div key={i} className="font-mono text-[10px] text-purple-300 bg-gray-900/60 rounded px-2 py-0.5 truncate">
                            {fn}
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              </div>
            )}
            <PublishEoCard files={projectFiles} projectName={projectName} contract={previewContract} />
          </div>
        )}

        {}
        {tab === 'abi' && (
          <div className="space-y-2">
            <div className="text-xs text-gray-400 font-semibold uppercase tracking-wider mb-3">
              Public Functions
            </div>
            {activeFile?.endsWith('.urego') ? (
              abiFunctions.length > 0 ? (
                abiFunctions.map((sig, i) => (
                  <button
                    key={i}
                    onClick={() => copyToClipboard(sig)}
                    className="w-full text-left font-mono text-xs bg-gray-700/50 hover:bg-gray-700 border border-gray-600 hover:border-blue-500 rounded px-2 py-1.5 text-blue-300 transition-colors"
                    title="Click to copy"
                  >
                    {sig}
                  </button>
                ))
              ) : (
                <div className="text-xs text-gray-500 py-4 text-center">
                  No public functions found
                </div>
              )
            ) : (
              <div className="text-xs text-gray-500 py-4 text-center">
                Open a .urego file to see its interface
              </div>
            )}
          </div>
        )}

        {}
        {tab === 'preview' && (
          <div className="h-full flex flex-col">
            {isHtml ? (
              <>
                <div className="px-3 py-2 shrink-0 border-b border-gray-700 space-y-1">
                  <div className="text-xs text-gray-400">Live Preview</div>
                  <input
                    value={previewContract}
                    onChange={(e) => onPreviewContractChange(e.target.value.trim())}
                    placeholder="Contract this page talks to"
                    className="w-full bg-gray-900 text-white text-[11px] font-mono px-2 py-1 rounded border border-gray-600 focus:outline-none focus:border-blue-500"
                  />
                  <div className="text-[10px] text-gray-500">
                    The page gets window.ego: read, send, activity, state, account
                  </div>
                </div>
                <iframe
                  ref={previewFrame}
                  srcDoc={withEgoBridge(currentContent, previewContract)}
                  sandbox="allow-scripts"
                  className="flex-1 bg-white w-full"
                  title="dApp Preview"
                />
              </>
            ) : (
              <div className="text-xs text-gray-500 py-4 text-center">
                Open an .html file to preview your dApp frontend
              </div>
            )}
          </div>
        )}
      </div>

      {pendingSend && (
        <div className="fixed inset-0 bg-black/60 z-50 flex items-center justify-center p-4">
          <div className="bg-gray-800 border border-gray-600 rounded-xl shadow-2xl p-5 w-96 space-y-3">
            <div className="text-white font-semibold text-sm">Send a transaction?</div>
            <div className="text-gray-300 text-xs">
              The page in the preview wants to call{' '}
              <span className="font-mono text-purple-300">{pendingSend.entrypoint}()</span> on{' '}
              <span className="font-mono">{previewContract.slice(0, 10)}…{previewContract.slice(-6)}</span>.
            </div>
            {pendingSend.args && (
              <div className="text-xs font-mono bg-gray-900 rounded px-2 py-1.5 break-all text-gray-200 max-h-32 overflow-y-auto">
                {pendingSend.args}
              </div>
            )}
            <div className="text-gray-400 text-xs">
              Fee 0.6 EGOC. Every node applies it once its block is final.
            </div>
            <div className="flex gap-2 justify-end">
              <button
                onClick={() => { pendingSend.decide(false); setPendingSend(null); }}
                className="px-4 py-1.5 bg-gray-700 hover:bg-gray-600 text-white text-xs rounded-lg transition-colors cursor-pointer"
              >
                Cancel
              </button>
              <button
                onClick={() => { pendingSend.decide(true); setPendingSend(null); }}
                className="px-4 py-1.5 bg-blue-600 hover:bg-blue-500 text-white text-xs rounded-lg transition-colors cursor-pointer"
              >
                Send
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

interface TemplateModalProps {
  onClose: () => void;
  onSelect: (tpl: (typeof TEMPLATES)[number]) => void;
}

function TemplateModal({ onClose, onSelect }: TemplateModalProps) {
  return (
    <div className="fixed inset-0 bg-black/70 z-50 flex items-center justify-center p-6">
      <div className="bg-gray-800 rounded-xl border border-gray-600 w-full max-w-2xl max-h-[80vh] flex flex-col shadow-2xl">
        <div className="flex items-center justify-between p-4 border-b border-gray-700">
          <h2 className="text-white font-semibold">Contract Templates</h2>
          <button onClick={onClose} className="text-gray-400 hover:text-white text-xl leading-none">×</button>
        </div>
        <div className="overflow-y-auto p-4 grid grid-cols-2 gap-3">
          {TEMPLATES.map((tpl) => (
            <button
              key={tpl.name}
              onClick={() => { onSelect(tpl); onClose(); }}
              className="text-left bg-gray-700/50 hover:bg-gray-700 border border-gray-600 hover:border-blue-500 rounded-xl p-4 transition-colors"
            >
              <div className="text-2xl mb-2">{tpl.icon}</div>
              <div className="text-white font-medium text-sm">{tpl.name}</div>
              <div className="text-gray-400 text-xs mt-1">{tpl.description}</div>
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}

interface NewProjectModalProps {
  onConfirm: (name: string) => void;
  onCancel: () => void;
}

function NewProjectModal({ onConfirm, onCancel }: NewProjectModalProps) {
  const [name, setName] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setTimeout(() => inputRef.current?.focus(), 50);
  }, []);

  function submit() {
    const trimmed = name.trim();
    if (trimmed) onConfirm(trimmed);
  }

  return (
    <div className="fixed inset-0 bg-black/60 z-50 flex items-center justify-center p-4">
      <div className="bg-gray-800 border border-gray-600 rounded-xl shadow-2xl p-5 w-80 space-y-4">
        <div className="text-white font-semibold text-sm">New Project</div>
        <input
          ref={inputRef}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') submit();
            if (e.key === 'Escape') onCancel();
          }}
          placeholder="Project name"
          className="w-full bg-gray-900 border border-gray-600 rounded-lg px-3 py-2 text-sm text-white placeholder-gray-500 focus:outline-none focus:border-blue-500"
        />
        <div className="flex gap-2 justify-end">
          <button
            onClick={onCancel}
            className="px-4 py-1.5 bg-gray-700 hover:bg-gray-600 text-white text-xs rounded-lg transition-colors"
          >
            Cancel
          </button>
          <button
            onClick={submit}
            disabled={!name.trim()}
            className="px-4 py-1.5 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 text-white text-xs rounded-lg transition-colors"
          >
            Create
          </button>
        </div>
      </div>
    </div>
  );
}

export default function IDEPage() {
  const navigate = useNavigate();
  const { theme } = useTheme();
  const L = theme === 'light'; // shorthand: L = light mode
  const [projects, setProjects] = useState<Record<string, Project>>({});
  const [activeProject, setActiveProject] = useState<string | null>(null);
  const [activeFile, setActiveFile] = useState<string | null>(null);
  const [openTabs, setOpenTabs] = useState<string[]>([]);
  const MAX_TABS = 3;
  function addTab(path: string, active?: string) {
    setOpenTabs(prev => {
      if (prev.includes(path)) return prev;
      if (prev.length < MAX_TABS) return [...prev, path];
      // evict oldest tab that isn't currently active
      const evictIdx = prev.findIndex(t => t !== (active ?? path));
      const next = [...prev];
      next.splice(evictIdx === -1 ? 0 : evictIdx, 1);
      return [...next, path];
    });
  }
  const [compiling, setCompiling] = useState(false);
  const [compileResult, setCompileResult] = useState<CompileResult | null>(null);
  const [deployResult, setDeployResult] = useState<DeployResult | null>(null);
  const [deployLive, setDeployLive] = useState(false);
  const [dryRunResult, setDryRunResult] = useState<DryRunResult | null>(null);
  const [previewContract, setPreviewContract] = useState('');
  const livePoll = useRef<number | null>(null);
  const [deploying, setDeploying] = useState(false);
  const [deployNetwork, setDeployNetwork] = useState<DeployNetwork>('testnet');
  const [consoleLogs, setConsoleLogs] = useState<ConsoleLog[]>([]);
  const [rightTab, setRightTab] = useState<RightTab>('build');
  const [showTemplates, setShowTemplates] = useState(false);
  const [showNewProject, setShowNewProject] = useState(false);
  const [deleteConfirmPath, setDeleteConfirmPath] = useState<string | null>(null);
  const [nodeUrl, setNodeUrl] = useState(RPC_URL);
  const [initArgs, setInitArgs] = useState('');
  const [consoleOpen,   setConsoleOpen]   = useState(true);
  const [consoleHeight, setConsoleHeight] = useState(140);
  const [sidebarOpen,   setSidebarOpen]   = useState(true);
  const [fileMenuOpen,  setFileMenuOpen]  = useState(false);
  const fileMenuRef = useRef<HTMLDivElement>(null);
  const consoleRef      = useRef<HTMLDivElement>(null);
  const saveTimerRef    = useRef<ReturnType<typeof setTimeout> | null>(null);

  const editorRef       = useRef<any>(null);
  const consoleResizeRef = useRef<{ startY: number; startH: number } | null>(null);

  useEffect(() => {
    let loaded = loadProjects();
    if (Object.keys(loaded).length === 0) {
      const helloTpl = TEMPLATES.find((t) => t.name === 'Hello World')!;
      const proj = buildProjectFromTemplate(helloTpl);
      loaded = { [proj.name]: proj };
      saveProjects(loaded);
    } else {

      const legacyMarkers = ['storage_set_str', 'storage_get_str', 'emit MessageSet(', 'emit Transfer(', 'emit EscrowCreated(', 'emit Proposed(', 'address_to_str(', 'u64_to_str(', 'caller()', 'require(', 'zero_address('];
      let migrated = false;
      for (const tpl of TEMPLATES) {
        const proj = loaded[tpl.name];
        if (!proj) continue;
        for (const [path, tplContent] of Object.entries(tpl.files)) {
          if (!path.endsWith('.urego')) continue;
          const existing = proj.files[path]?.content ?? '';
          if (legacyMarkers.some((m) => existing.includes(m))) {
            proj.files[path] = { name: path.split('/').pop()!, content: tplContent, language: 'rust' };
            migrated = true;
          }
        }
      }
      if (migrated) saveProjects(loaded);
    }
    setProjects(loaded);
    const firstKey = Object.keys(loaded)[0];
    setActiveProject(firstKey);
    const firstFile = Object.keys(loaded[firstKey].files)[0] ?? null;
    setActiveFile(firstFile);
    if (firstFile) setOpenTabs([firstFile]);
  }, []);

  useEffect(() => {
    if (consoleRef.current) {
      consoleRef.current.scrollTop = consoleRef.current.scrollHeight;
    }
  }, [consoleLogs]);

  useEffect(() => {
    function onMove(e: MouseEvent) {
      const r = consoleResizeRef.current;
      if (!r) return;
      const dy = r.startY - e.clientY;
      setConsoleHeight(Math.max(28, Math.min(600, r.startH + dy)));
    }
    function onUp() { consoleResizeRef.current = null; }
    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
    return () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
    };
  }, []);

  useEffect(() => {
    if (!fileMenuOpen) return;
    function handleClickOutside(e: MouseEvent) {
      if (fileMenuRef.current && !fileMenuRef.current.contains(e.target as Node)) {
        setFileMenuOpen(false);
      }
    }
    document.addEventListener('mousedown', handleClickOutside);
    return () => document.removeEventListener('mousedown', handleClickOutside);
  }, [fileMenuOpen]);

  const addLog = useCallback((level: ConsoleLog['level'], msg: string) => {
    setConsoleLogs((prev) => {
      const next = [...prev, { ts: nowTs(), level, msg }];
      return next.length > 500 ? next.slice(next.length - 500) : next;
    });
  }, []);

  const currentProject = activeProject ? projects[activeProject] : null;
  const currentFile = currentProject && activeFile ? currentProject.files[activeFile] : null;
  const currentContent = currentFile?.content ?? '';

  const handleEditorChange = useCallback(
    (value: string | undefined) => {
      if (!activeProject || !activeFile || value === undefined) return;
      if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
      saveTimerRef.current = setTimeout(() => {
        setProjects((prev) => {
          const updated = {
            ...prev,
            [activeProject]: {
              ...prev[activeProject],
              files: {
                ...prev[activeProject].files,
                [activeFile]: {
                  ...prev[activeProject].files[activeFile],
                  content: value,
                },
              },
            },
          };
          saveProjects(updated);
          return updated;
        });
      }, 500);
    },
    [activeProject, activeFile]
  );

  function createNewProject(name: string) {
    const proj: Project = {
      name,
      files: {
        'src/main.urego': {
          name: 'main.urego',
          content: '// New Ego Contract\ncontract MyContract {\n\n}',
          language: 'rust',
        },
        'ego.toml': {
          name: 'ego.toml',
          content: `[project]\nname = "${name.toLowerCase().replace(/\s+/g, '-')}"\nversion = "0.1.0"\n\n[network]\ntestnet = "https://rpc.egoblockchain.com"\n`,
          language: 'ini',
        },
      },
    };
    setProjects((prev) => {
      const updated = { ...prev, [name]: proj };
      saveProjects(updated);
      return updated;
    });
    setActiveProject(name);
    setActiveFile('src/main.urego');
    setOpenTabs(['src/main.urego']);
    setCompileResult(null);
    setDeployResult(null);
    addLog('info', `Created project "${name}"`);
  }

  function loadTemplate(tpl: (typeof TEMPLATES)[number]) {
    const proj = buildProjectFromTemplate(tpl);
    const key = proj.name;
    setProjects((prev) => {
      const updated = { ...prev, [key]: proj };
      saveProjects(updated);
      return updated;
    });
    setActiveProject(key);
    const firstTplFile = Object.keys(proj.files)[0] ?? null;
    setActiveFile(firstTplFile);
    setOpenTabs(firstTplFile ? [firstTplFile] : []);
    setCompileResult(null);
    setDeployResult(null);
    addLog('info', `Loaded template "${tpl.name}"`);
  }

  function handleNewFile(filename: string) {
    if (!activeProject) return;
    const safe = sanitizeFilePath(filename);
    if (!safe) return;
    setProjects((prev) => {
      const updated = {
        ...prev,
        [activeProject]: {
          ...prev[activeProject],
          files: {
            ...prev[activeProject].files,
            [safe]: {
              name: safe.split('/').pop()!,
              content: '',
              language: getLanguage(safe),
            },
          },
        },
      };
      saveProjects(updated);
      return updated;
    });
    setActiveFile(safe);
    addTab(safe, activeFile ?? undefined);
    addLog('info', `Created file "${safe}"`);
  }

  function handleNewFolder(firstFilePath: string) {
    handleNewFile(firstFilePath);
  }

  function handleMoveFolder(fromFolder: string, toFolder: string) {
    if (!activeProject || fromFolder === toFolder) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const newFiles: typeof files = {};
      for (const [path, file] of Object.entries(files)) {
        if (path.startsWith(`${fromFolder}/`)) {
          const filename = path.slice(fromFolder.length + 1);
          const newPath = toFolder ? `${toFolder}/${filename}` : filename;
          newFiles[newPath] = { ...file, name: file.name };
        } else {
          newFiles[path] = file;
        }
      }
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files: newFiles } };
      saveProjects(updated);
      return updated;
    });
    setActiveFile(prev => {
      if (!prev?.startsWith(`${fromFolder}/`)) return prev;
      const filename = prev.slice(fromFolder.length + 1);
      return toFolder ? `${toFolder}/${filename}` : filename;
    });
    setOpenTabs(prev => prev.map(t => {
      if (!t.startsWith(`${fromFolder}/`)) return t;
      const filename = t.slice(fromFolder.length + 1);
      return toFolder ? `${toFolder}/${filename}` : filename;
    }));
    addLog('info', `Moved folder "${fromFolder}/" → "${toFolder || 'root'}"`);
  }

  function handleMoveFile(from: string, to: string) {
    if (!activeProject || from === to) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const file = files[from];
      if (!file) return prev;
      delete files[from];
      files[to] = { ...file, name: to.split('/').pop()! };
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    if (activeFile === from) setActiveFile(to);
    setOpenTabs(prev => prev.map(t => t === from ? to : t));
    addLog('info', `Moved "${from}" → "${to}"`);
  }

  function handleDeleteFolder(folder: string) {
    if (!activeProject) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const toDelete = Object.keys(files).filter(p => p.startsWith(`${folder}/`));
      for (const p of toDelete) delete files[p];
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    setOpenTabs(prev => {
      const next = prev.filter(t => !t.startsWith(`${folder}/`));
      if (activeFile?.startsWith(`${folder}/`)) {
        setActiveFile(next[next.length - 1] ?? null);
      }
      return next;
    });
    addLog('info', `Deleted folder "${folder}/"`);
  }

  function handleCopyFile(from: string, to: string) {
    if (!activeProject) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const file = files[from];
      if (!file) return prev;

      let dest = to;
      if (files[dest]) {
        const dot = dest.lastIndexOf('.');
        dest = dot > 0 ? `${dest.slice(0, dot)}_copy${dest.slice(dot)}` : `${dest}_copy`;
      }
      files[dest] = { ...file, name: dest.split('/').pop()! };
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    addLog('info', `Copied "${from}" → "${to}"`);
  }

  function handleCopyFolder(fromFolder: string, toFolder: string) {
    if (!activeProject) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      for (const [path, file] of Object.entries(files)) {
        if (!path.startsWith(`${fromFolder}/`)) continue;
        const filename = path.slice(fromFolder.length + 1);
        const newPath = toFolder ? `${toFolder}/${filename}` : filename;
        if (!files[newPath]) files[newPath] = { ...file, name: file.name };
      }
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    addLog('info', `Copied folder "${fromFolder}/" → "${toFolder || 'root'}"`);
  }

  function handleRenameFile(oldPath: string, newPath: string) {
    if (!activeProject || oldPath === newPath) return;
    const safeNew = sanitizeFilePath(newPath);
    if (!safeNew) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const file = files[oldPath];
      if (!file) return prev;
      delete files[oldPath];
      files[safeNew] = { ...file, name: safeNew.split('/').pop()! };
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    if (activeFile === oldPath) setActiveFile(safeNew);
    setOpenTabs(prev => prev.map(t => t === oldPath ? safeNew : t));
    addLog('info', `Renamed "${oldPath}" → "${safeNew}"`);
  }

  function handleRenameFolder(oldFolder: string, newFolder: string) {
    if (!activeProject || oldFolder === newFolder) return;
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      const updated_files: typeof files = {};
      for (const [path, file] of Object.entries(files)) {
        if (path.startsWith(`${oldFolder}/`)) {
          const newPath = `${newFolder}/${path.slice(oldFolder.length + 1)}`;
          updated_files[newPath] = { ...file, name: file.name };
        } else {
          updated_files[path] = file;
        }
      }
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files: updated_files } };
      saveProjects(updated);
      return updated;
    });
    setActiveFile(prev => prev?.startsWith(`${oldFolder}/`) ? prev.replace(`${oldFolder}/`, `${newFolder}/`) : prev);
    setOpenTabs(prev => prev.map(t => t.startsWith(`${oldFolder}/`) ? t.replace(`${oldFolder}/`, `${newFolder}/`) : t));
    addLog('info', `Renamed folder "${oldFolder}" → "${newFolder}"`);
  }

  function handleDeleteFile(path: string) {
    setDeleteConfirmPath(path);
  }

  function confirmDelete() {
    if (!activeProject || !deleteConfirmPath) return;
    const path = deleteConfirmPath;
    setDeleteConfirmPath(null);
    setProjects((prev) => {
      const files = { ...prev[activeProject].files };
      delete files[path];
      const updated = { ...prev, [activeProject]: { ...prev[activeProject], files } };
      saveProjects(updated);
      return updated;
    });
    setOpenTabs(prev => {
      const next = prev.filter(t => t !== path);
      if (activeFile === path) {
        setActiveFile(next[next.length - 1] ?? null);
      }
      return next;
    });
    addLog('info', `Deleted file "${path}"`);
  }

  async function compile() {
    if (!activeFile?.endsWith('.urego')) {
      addLog('error', 'Open a .urego file to compile');
      return;
    }
    setCompiling(true);
    setCompileResult(null);
    addLog('info', `Compiling ${activeFile}...`);
    try {
      const result = await invoke<{ wasm_hex: string; size: number }>('compile_urego', {
        source: currentContent,
      });
      setCompileResult({ success: true, wasm_hex: result.wasm_hex, size: result.size });
      addLog('success', `✓ Compiled ${activeFile} (${(result.size / 1024).toFixed(1)} KB WASM)`);
      setRightTab('deploy');
    } catch (e: unknown) {
      const msg = String(e);
      setCompileResult({ success: false, error: msg });
      addLog('error', `✗ ${msg}`);
    } finally {
      setCompiling(false);
    }
  }

  useEffect(() => {
    let saved = '';
    try { saved = localStorage.getItem(`ego-ide-contract:${activeProject ?? ''}`) ?? ''; } catch { }
    setPreviewContract(saved);
  }, [activeProject]);

  useEffect(() => () => { if (livePoll.current) window.clearInterval(livePoll.current); }, []);

  function rememberContract(addr: string) {
    setPreviewContract(addr);
    try { localStorage.setItem(`ego-ide-contract:${activeProject ?? ''}`, addr); } catch { }
  }

  function watchUntilLive(addr: string) {
    if (livePoll.current) window.clearInterval(livePoll.current);
    const started = Date.now();
    livePoll.current = window.setInterval(async () => {
      try {
        const info = await invoke<{ address: string } | null>('get_contract', { contractAddr: addr });
        if (info) {
          setDeployLive(true);
          addLog('success', `✓ ${addr} is live on chain. Every node now runs it, and the preview can use it.`);
        } else if (Date.now() - started < 5 * 60_000) {
          return;
        } else {
          addLog('info', `Still waiting for ${addr} to go live. The chain may be catching up; check the Contracts page later.`);
        }
      } catch {
        return;
      }
      if (livePoll.current) window.clearInterval(livePoll.current);
      livePoll.current = null;
    }, 4000);
  }

  function mainSource(): string {
    if (!activeFile?.endsWith('.urego') && currentProject) {
      const mainFile = currentProject.files['src/main.urego'];
      if (mainFile) return mainFile.content;
    }
    return currentContent;
  }

  async function dryRun() {
    if (!compileResult?.success || !compileResult.wasm_hex) {
      addLog('error', 'Compile successfully before dry run');
      return;
    }
    setDryRunResult(null);
    setDeployResult(null);
    try {
      const result = await invoke<DryRunResult>('preview_contract_deploy', {
        args: { wasm_hex: compileResult.wasm_hex, init_args_hex: encodeInitArgs(initArgs) },
      });
      setDryRunResult(result);
      addLog('info', `🔬 Dry run: init() ran here in ${result.ru_used.toLocaleString()} RU. Nothing was sent.`);
      addLog('info', result.already_deployed
        ? `   You already deployed this exact code at ${result.contract_address}.`
        : `   If you deploy, the contract will live at ${result.contract_address}.`);
    } catch (e: unknown) {
      addLog('error', `✗ Dry run failed: ${plainError(e)}`);
    }
  }

  async function deploy() {
    if (!compileResult?.success || !compileResult.wasm_hex) {
      addLog('error', 'Compile successfully before deploying');
      return;
    }
    setDeploying(true);
    setDryRunResult(null);
    setDeployLive(false);
    addLog('info', 'Checking init() here, then sending the deploy…');
    try {
      const result = await invoke<DeployResult>('deploy_contract', {
        args: {
          wasm_hex:      compileResult.wasm_hex,
          init_args_hex: encodeInitArgs(initArgs),
          name:          activeProject || '',
          abi:           extractABI(mainSource()),
        },
      });
      setDeployResult(result);
      rememberContract(result.contract_address);
      addLog('success', `✓ Deploy sent for ${result.contract_address}`);
      addLog('info', '   Every node runs init() once the block is final, usually within a minute.');
      watchUntilLive(result.contract_address);
    } catch (e: unknown) {
      addLog('error', `✗ Deploy failed: ${plainError(e)}`);
    } finally {
      setDeploying(false);
    }
  }

  async function flattenEntries(
    entries: FileEntry[],
    rootPath: string,
  ): Promise<{ rel: string; full: string }[]> {
    const result: { rel: string; full: string }[] = [];
    for (const entry of entries) {
      if (entry.children) {
        const nested = await flattenEntries(entry.children, rootPath);
        result.push(...nested);
      } else if (entry.path) {

        const norm = entry.path.replace(/\\/g, '/');
        const base = rootPath.replace(/\\/g, '/').replace(/\/$/, '');
        const rel  = norm.startsWith(base + '/') ? norm.slice(base.length + 1) : norm.split('/').pop()!;
        result.push({ rel, full: entry.path });
      }
    }
    return result;
  }

  async function handleOpenProjectFromDisk() {
    const chosen = await dialogOpen({ directory: true, recursive: true, multiple: false, title: 'Open Project Folder' });
    if (!chosen || typeof chosen !== 'string') return;

    const projectName = chosen.replace(/\\/g, '/').split('/').pop() || 'Imported Project';
    addLog('info', `Importing project "${projectName}"…`);

    try {
      const entries = await readDir(chosen, { recursive: true });
      const flat    = await flattenEntries(entries, chosen);

      if (flat.length > MAX_IMPORT_FILES) {
        addLog('error', `Project has ${flat.length} files — import is capped at ${MAX_IMPORT_FILES}. Open a smaller folder.`);
        return;
      }

      const files: Record<string, ProjectFile> = {};
      for (const { rel, full } of flat) {
        try {
          const content = await readTextFile(full);
          const safeRel = sanitizeFilePath(rel);
          if (safeRel) files[safeRel] = { name: safeRel.split('/').pop()!, content, language: getLanguage(safeRel) };
        } catch {
          // skip unreadable / binary files silently
        }
      }

      if (Object.keys(files).length === 0) {
        addLog('error', 'No readable files found in that folder.');
        return;
      }

      setProjects(prev => {
        const updated = { ...prev, [projectName]: { name: projectName, files } };
        saveProjects(updated);
        return updated;
      });
      setActiveProject(projectName);
      const firstFile = Object.keys(files).find(f => f.endsWith('.urego')) ?? Object.keys(files)[0] ?? null;
      setActiveFile(firstFile);
      setOpenTabs(firstFile ? [firstFile] : []);
      setCompileResult(null);
      setDeployResult(null);
      addLog('success', `✓ Imported "${projectName}" — ${Object.keys(files).length} files`);
    } catch (e) {
      addLog('error', `Import failed: ${String(e)}`);
    }
  }

  async function handleSaveProjectToDisk() {
    if (!currentProject) return;

    const destDir = await dialogOpen({ directory: true, recursive: true, multiple: false, title: 'Choose Save Location' });
    if (!destDir || typeof destDir !== 'string') return;

    const sep   = destDir.includes('\\') ? '\\' : '/';
    const root  = `${destDir}${sep}${currentProject.name}`;

    try {
      await createDir(root, { recursive: true });
      for (const [filePath, file] of Object.entries(currentProject.files)) {
        const parts   = filePath.split('/');
        const fileDir = parts.length > 1 ? `${root}${sep}${parts.slice(0, -1).join(sep)}` : root;
        await createDir(fileDir, { recursive: true });
        await writeTextFile(`${fileDir}${sep}${parts[parts.length - 1]}`, file.content);
      }
      addLog('success', `✓ Project saved to ${root}`);
    } catch (e) {
      addLog('error', `Save failed: ${String(e)}`);
    }
  }

  async function handleSaveCurrentFile() {
    if (!currentFile || !activeFile) return;
    const destDir = await dialogOpen({ directory: true, multiple: false, title: 'Save File To…' });
    if (!destDir || typeof destDir !== 'string') return;
    const sep      = destDir.includes('\\') ? '\\' : '/';
    const filename = activeFile.split('/').pop()!;
    try {
      await writeTextFile(`${destDir}${sep}${filename}`, currentFile.content);
      addLog('success', `✓ Saved ${filename} to disk`);
    } catch (e) {
      addLog('error', `Save failed: ${String(e)}`);
    }
  }

  return (
    <div className={`h-full flex flex-col overflow-hidden ${L ? 'bg-white' : 'bg-gray-900'}`}>
      {}
      <div className={`shrink-0 flex items-center gap-2 px-3 py-2 border-b ${L ? 'bg-gray-100 border-gray-300' : 'bg-gray-800 border-gray-700'}`}>
        {}
        <button
          onClick={() => setSidebarOpen(v => !v)}
          title={sidebarOpen ? 'Hide file tree' : 'Show file tree'}
          className={`p-1 rounded transition-colors ${L ? 'text-gray-500 hover:text-gray-900 hover:bg-gray-200' : 'text-gray-400 hover:text-white hover:bg-gray-700'}`}
        >
          <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor">
            <path d="M1 2h14v1H1zm0 5h10v1H1zm0 5h14v1H1z"/>
            {sidebarOpen && <path d="M13 5l3 3-3 3V5z" className="text-blue-400" fill="currentColor"/>}
          </svg>
        </button>
        <span className={`font-semibold text-sm ${L ? 'text-gray-900' : 'text-white'}`}>dApp IDE</span>
        <span className={L ? 'text-gray-400' : 'text-gray-600'}>|</span>
        {}
        <select
          value={activeProject ?? ''}
          onChange={(e) => {
            const key = e.target.value;
            setActiveProject(key);
            const firstFile = Object.keys(projects[key]?.files ?? {})[0] ?? null;
            setActiveFile(firstFile);
            setOpenTabs(firstFile ? [firstFile] : []);
            setCompileResult(null);
            setDeployResult(null);
          }}
          className={`text-xs px-2 py-1 rounded border focus:outline-none focus:border-blue-500 ${L ? 'bg-white text-gray-800 border-gray-300' : 'bg-gray-700 text-white border-gray-600'}`}
        >
          {Object.keys(projects).map((k) => (
            <option key={k} value={k}>{k}</option>
          ))}
        </select>
        <div className="flex gap-2 ml-auto items-center">
          {}
          <button
            onClick={() => editorRef.current?.trigger('kbd', 'undo', null)}
            title="Undo (Ctrl+Z)"
            className={`px-2 py-1 text-xs rounded border transition-colors flex items-center gap-1 ${L ? 'bg-white hover:bg-gray-100 text-gray-700 border-gray-300' : 'bg-gray-700 hover:bg-gray-600 text-white border-gray-600'}`}
          >
            <svg width="11" height="11" viewBox="0 0 16 16" fill="currentColor"><path d="M2.5 6H9a4 4 0 0 1 0 8H5v-1.5h4a2.5 2.5 0 0 0 0-5H2.5l2 2-1 1L0 8l3.5-3.5 1 1-2 .5z"/></svg>
            Undo
          </button>
          {/* File menu dropdown */}
          <div className="relative" ref={fileMenuRef}>
            <button
              onClick={() => setFileMenuOpen(v => !v)}
              className={`px-3 py-1 text-xs rounded border transition-colors flex items-center gap-1 ${L ? 'bg-white hover:bg-gray-100 text-gray-700 border-gray-300' : 'bg-gray-700 hover:bg-gray-600 text-white border-gray-600'}`}
            >
              File
              <svg width="9" height="9" viewBox="0 0 9 9" fill="currentColor" className={`transition-transform ${fileMenuOpen ? 'rotate-180' : ''}`}>
                <path d="M1 2.5l3.5 4 3.5-4z"/>
              </svg>
            </button>
            {fileMenuOpen && (
              <div className={`absolute right-0 top-full mt-1 z-50 rounded-lg border shadow-xl py-1 min-w-[170px] ${L ? 'bg-white border-gray-300' : 'bg-gray-800 border-gray-600'}`}>
                <button
                  onClick={() => { setFileMenuOpen(false); setShowNewProject(true); }}
                  className={`w-full text-left px-3 py-2 text-xs flex items-center gap-2.5 transition-colors ${L ? 'text-gray-700 hover:bg-gray-100' : 'text-gray-200 hover:bg-gray-700'}`}
                >
                  <span>📄</span> New Project
                </button>
                <button
                  onClick={() => { setFileMenuOpen(false); handleOpenProjectFromDisk(); }}
                  className={`w-full text-left px-3 py-2 text-xs flex items-center gap-2.5 transition-colors ${L ? 'text-gray-700 hover:bg-gray-100' : 'text-gray-200 hover:bg-gray-700'}`}
                >
                  <span>📁</span> Open Folder…
                </button>
                <button
                  onClick={() => { setFileMenuOpen(false); setShowTemplates(true); }}
                  className={`w-full text-left px-3 py-2 text-xs flex items-center gap-2.5 transition-colors ${L ? 'text-gray-700 hover:bg-gray-100' : 'text-gray-200 hover:bg-gray-700'}`}
                >
                  <span>🧩</span> Templates
                </button>
                <div className={`my-1 border-t ${L ? 'border-gray-200' : 'border-gray-700'}`} />
                <button
                  onClick={() => { setFileMenuOpen(false); handleSaveProjectToDisk(); }}
                  disabled={!currentProject}
                  className={`w-full text-left px-3 py-2 text-xs flex items-center gap-2.5 transition-colors disabled:opacity-40 ${L ? 'text-gray-700 hover:bg-gray-100' : 'text-gray-200 hover:bg-gray-700'}`}
                >
                  <span>💾</span> Save Project…
                </button>
                <button
                  onClick={() => { setFileMenuOpen(false); handleSaveCurrentFile(); }}
                  disabled={!currentFile}
                  className={`w-full text-left px-3 py-2 text-xs flex items-center gap-2.5 transition-colors disabled:opacity-40 ${L ? 'text-gray-700 hover:bg-gray-100' : 'text-gray-200 hover:bg-gray-700'}`}
                >
                  <span>⬇</span> Save File…
                </button>
              </div>
            )}
          </div>
          <button
            onClick={compile}
            disabled={compiling}
            className="px-3 py-1 bg-blue-600 hover:bg-blue-500 disabled:bg-gray-600 text-white text-xs rounded transition-colors font-medium"
          >
            {compiling ? '⚙️ Compiling…' : '🔨 Compile'}
          </button>
          <button
            onClick={deploy}
            disabled={deploying || !compileResult?.success}
            className="px-3 py-1 bg-purple-600 hover:bg-purple-500 disabled:bg-gray-600 text-white text-xs rounded transition-colors font-medium"
          >
            {deploying ? '🚀 Deploying…' : '🚀 Deploy'}
          </button>
        </div>
      </div>

      {}
      <div className="flex-1 flex min-h-0">
        {}
        {currentProject && sidebarOpen && (
          <FileTree
            project={currentProject}
            activeFile={activeFile}
            onSelect={(path) => {
              setActiveFile(path);
              addTab(path, activeFile ?? undefined);
              setCompileResult(null);
            }}
            onDelete={handleDeleteFile}
            onDeleteFolder={handleDeleteFolder}
            onNewFile={handleNewFile}
            onNewFolder={handleNewFolder}
            onMoveFile={handleMoveFile}
            onMoveFolder={handleMoveFolder}
            onCopyFile={handleCopyFile}
            onCopyFolder={handleCopyFolder}
            onRenameFile={handleRenameFile}
            onRenameFolder={handleRenameFolder}
          />
        )}

        {}
        <div className="flex-1 min-w-0 flex flex-col">
          {}
          <div className={`shrink-0 flex items-center border-b overflow-x-auto min-h-[32px] ${L ? 'bg-gray-50 border-gray-300' : 'bg-gray-900 border-gray-700'}`}>
            {openTabs.map(tabPath => {
              const label    = tabPath.split('/').pop()!;
              const isActive = tabPath === activeFile;
              return (
                <div
                  key={tabPath}
                  onClick={() => { setActiveFile(tabPath); setCompileResult(null); }}
                  className={`flex items-center gap-1.5 px-3 py-1.5 border-r cursor-pointer shrink-0 group transition-colors ${L ? 'border-gray-300' : 'border-gray-700'} ${
                    isActive
                      ? L ? 'bg-white text-gray-900 border-t-2 border-t-blue-500' : 'bg-gray-800 text-white border-t-2 border-t-blue-500'
                      : L ? 'text-gray-500 hover:bg-white hover:text-gray-800' : 'text-gray-400 hover:bg-gray-800/60 hover:text-gray-200'
                  }`}
                >
                  <span className="text-[11px]">{getFileIcon(label)}</span>
                  <span className="text-xs">{label}</span>
                  <button
                    onClick={e => {
                      e.stopPropagation();
                      setOpenTabs(prev => {
                        const next = prev.filter(t => t !== tabPath);
                        if (activeFile === tabPath) setActiveFile(next[next.length - 1] ?? null);
                        return next;
                      });
                    }}
                    className="opacity-0 group-hover:opacity-100 ml-1 text-gray-500 hover:text-white text-[11px] leading-none rounded hover:bg-gray-600 w-4 h-4 flex items-center justify-center transition-all"
                    title="Close tab"
                  >
                    ×
                  </button>
                </div>
              );
            })}
          </div>
          <div className="flex-1 min-h-0">
            {currentFile ? (
              <Editor
                key={`${activeProject}::${activeFile}`}
                height="100%"
                theme={L ? 'vs' : 'vs-dark'}
                language={currentFile.language}
                value={currentFile.content}
                onChange={handleEditorChange}
                onMount={(editor) => { editorRef.current = editor; }}
                options={{
                  fontSize: 13,
                  minimap: { enabled: false },
                  wordWrap: 'on',
                  lineNumbers: 'on',
                  scrollBeyondLastLine: false,
                  automaticLayout: true,
                  padding: { top: 8 },
                  stickyScroll: { enabled: false },
                }}
              />
            ) : (
              <div className={`h-full flex items-center justify-center text-sm ${L ? 'bg-white text-gray-400' : 'text-gray-500'}`}>
                <div className="text-center space-y-2">
                  <div className="text-4xl">📄</div>
                  <div>Select a file or create a new project</div>
                  <button
                    onClick={() => setShowTemplates(true)}
                    className="mt-2 px-4 py-2 bg-blue-600 hover:bg-blue-500 text-white text-xs rounded-lg transition-colors"
                  >
                    Browse Templates
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>

        {}
        <RightPanel
          tab={rightTab}
          onTabChange={setRightTab}
          compiling={compiling}
          compileResult={compileResult}
          deployResult={deployResult}
          deployLive={deployLive}
          dryRunResult={dryRunResult}
          previewContract={previewContract}
          onPreviewContractChange={rememberContract}
          deploying={deploying}
          deployNetwork={deployNetwork}
          nodeUrl={nodeUrl}
          initArgs={initArgs}
          activeFile={activeFile}
          currentContent={currentContent}
          onCompile={compile}
          onDeploy={deploy}
          onDryRun={dryRun}
          onNetworkChange={setDeployNetwork}
          onNodeUrlChange={setNodeUrl}
          onInitArgsChange={setInitArgs}
          onNavigate={navigate}
          projectFiles={currentProject?.files ?? {}}
          projectName={currentProject?.name ?? activeProject ?? ''}
        />
      </div>

      {}
      <div
        className={`shrink-0 flex flex-col ${L ? 'bg-gray-50' : 'bg-black'}`}
        style={{ height: consoleOpen ? consoleHeight : 28 }}
      >
        {}
        {consoleOpen && (
          <div
            onMouseDown={e => { e.preventDefault(); consoleResizeRef.current = { startY: e.clientY, startH: consoleHeight }; }}
            className={`h-1 cursor-ns-resize shrink-0 transition-colors ${L ? 'bg-gray-300 hover:bg-blue-400' : 'bg-gray-700 hover:bg-blue-500'}`}
            title="Drag to resize"
          />
        )}
        <div className={`flex items-center justify-between px-3 py-1 border-b shrink-0 ${L ? 'border-gray-300' : 'border-gray-800'}`}>
          <button
            onClick={() => setConsoleOpen((v) => !v)}
            className={`text-xs font-mono flex items-center gap-1 ${L ? 'text-gray-600 hover:text-gray-900' : 'text-gray-400 hover:text-white'}`}
          >
            <span>{consoleOpen ? '▼' : '▶'}</span>
            <span>Console</span>
            {consoleLogs.length > 0 && (
              <span className={`rounded px-1 ml-1 ${L ? 'bg-gray-200 text-gray-600' : 'bg-gray-700 text-gray-300'}`}>{consoleLogs.length}</span>
            )}
          </button>
          {consoleOpen && (
            <div className="flex items-center gap-3">
              <span className={`text-[10px] ${L ? 'text-gray-400' : 'text-gray-600'}`}>drag top edge to resize</span>
              <button
                onClick={() => setConsoleLogs([])}
                className={`text-xs ${L ? 'text-gray-500 hover:text-gray-900' : 'text-gray-500 hover:text-white'}`}
              >
                Clear
              </button>
            </div>
          )}
        </div>
        {consoleOpen && (
          <div ref={consoleRef} className="flex-1 overflow-y-auto">
            {consoleLogs.length === 0 ? (
              <div className={`px-3 py-1 font-mono text-xs ${L ? 'text-gray-400' : 'text-gray-600'}`}>Ready.</div>
            ) : (
              consoleLogs.map((log, i) => (
                <div
                  key={i}
                  className={`px-3 py-0.5 font-mono text-xs ${
                    log.level === 'error'
                      ? 'text-red-500'
                      : log.level === 'success'
                      ? 'text-green-600'
                      : L ? 'text-gray-600' : 'text-gray-400'
                  }`}
                >
                  <span className={L ? 'text-gray-400' : 'text-gray-600'}>[{log.ts}]</span> {log.msg}
                </div>
              ))
            )}
          </div>
        )}
      </div>

      {}
      {showTemplates && (
        <TemplateModal onClose={() => setShowTemplates(false)} onSelect={loadTemplate} />
      )}

      {showNewProject && (
        <NewProjectModal
          onConfirm={(name) => { setShowNewProject(false); createNewProject(name); }}
          onCancel={() => setShowNewProject(false)}
        />
      )}

      {deleteConfirmPath && (
        <DeleteConfirm
          path={deleteConfirmPath}
          onConfirm={confirmDelete}
          onCancel={() => setDeleteConfirmPath(null)}
        />
      )}
    </div>
  );
}
