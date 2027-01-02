import { appName } from './lib/network';
import React, { createContext, useContext, useEffect, useState } from 'react';
import { BrowserRouter as Router, Routes, Route, Navigate } from 'react-router-dom';
import { invoke } from '@tauri-apps/api/tauri';
import { open as openUrl } from '@tauri-apps/api/shell';
import { emit, listen } from '@tauri-apps/api/event';
import Layout from './components/Layout';
import TitleBar from './components/TitleBar';
import WelcomeScreen from './pages/WelcomeScreen';
import WalletPage from './pages/WalletPage';
import EgoSafePage from './pages/EgoSafePage';
import CoveragePage from './pages/CoveragePage';
import StoragePage from './pages/StoragePage';
import EarningsPage from './pages/EarningsPage';
import StakingPage from './pages/StakingPage';
import ExplorerPage from './pages/ExplorerPage';
import SettingsPage from './pages/SettingsPage';
import MarketPage from './pages/MarketPage';
import MessengerPage from './pages/MessengerPage';
import ContractsPage from './pages/ContractsPage';
import IDEPage from './pages/IDEPage';
import GovernancePage from './pages/GovernancePage';
import HostingPage from './pages/HostingPage';
import ComputePage from './pages/ComputePage';
import P2PPage from './pages/P2PPage';
import GamePage from './pages/GamePage';
import BlockHopPage from './pages/BlockHopPage';
import TradeRoom from './pages/p2p/TradeRoom';
import RegistrationFlow from './components/RegistrationFlow';
import SyncBanner from './components/SyncBanner';
import VpnBanner from './components/VpnBanner';
import { GlobalLockScreen } from './components/GlobalLockScreen';
import TotpPrompt from './components/TotpPrompt';

type Theme = 'dark' | 'light';

interface ThemeCtx {
  theme: Theme;
  toggleTheme: () => void;
}

export const ThemeContext = createContext<ThemeCtx>({
  theme: 'dark',
  toggleTheme: () => {},
});

export function useTheme() {
  return useContext(ThemeContext);
}

export interface WalletInfo {
  address: string;
  public_key_ed25519: string;
  public_key_dilithium: string;
  public_key_kyber: string;
  balance_uegoc: number;
  balance_formatted: string;
  is_new_wallet: boolean;
}

export interface WalletEntry {
  id: string;
  name: string;
  address: string;
  created_at: number;
}

export interface WalletRegistry {
  active_id: string;
  wallets: WalletEntry[];
}

interface WalletCtx {
  wallet: WalletInfo | null;
  registry: WalletRegistry | null;
  loading: boolean;
  reload: () => void;
  reloadRegistry: () => void;
}

export const WalletContext = createContext<WalletCtx>({
  wallet: null,
  registry: null,
  loading: true,
  reload: () => {},
  reloadRegistry: () => {},
});

export function useWallet() {
  return useContext(WalletContext);
}

const CONSENT_KEY = 'ego-terms-agreed-v1';

const ConsentGate: React.FC<{ onAccept: () => void }> = ({ onAccept }) => {
  const [checked, setChecked] = useState(false);

  return (
    <div className="min-h-screen bg-gray-900 flex items-center justify-center p-6">
      <div className="w-full max-w-md bg-gray-800 rounded-2xl shadow-2xl overflow-hidden">
        {}
        <div className="px-8 py-6 border-b border-gray-700 text-center">
          <img src="/ego_logo.png" alt="Ego" className="w-20 h-20 mx-auto mb-3 select-none rounded-full" draggable={false} />
          <h1 className="text-xl font-bold text-white">Welcome to {appName()}</h1>
          <p className="text-sm text-gray-400 mt-1">Quantum-Safe Blockchain Node</p>
        </div>

        {}
        <div className="px-8 py-6 space-y-5">
          <p className="text-sm text-gray-300 leading-relaxed">
            Before continuing, please read and agree to the Ego Blockchain legal documents below.
            By installing and using this software you agree to be bound by these terms.
          </p>

          {}
          <div className="space-y-2">
            <button
              onClick={() => openUrl('https://egoblockchain.com/terms')}
              className="w-full flex items-center gap-3 px-4 py-3 bg-gray-700 hover:bg-gray-600 rounded-xl transition-colors text-left group"
            >
              <span className="text-blue-400 text-lg">📄</span>
              <div className="flex-1 min-w-0">
                <div className="text-sm font-medium text-white">Terms of Service</div>
                <div className="text-xs text-blue-400 group-hover:underline truncate">
                  https:
                </div>
              </div>
              <span className="text-gray-500 text-xs shrink-0">↗</span>
            </button>

            <button
              onClick={() => openUrl('https://egoblockchain.com/privacy')}
              className="w-full flex items-center gap-3 px-4 py-3 bg-gray-700 hover:bg-gray-600 rounded-xl transition-colors text-left group"
            >
              <span className="text-purple-400 text-lg">🔒</span>
              <div className="flex-1 min-w-0">
                <div className="text-sm font-medium text-white">Privacy Policy</div>
                <div className="text-xs text-blue-400 group-hover:underline truncate">
                  https:
                </div>
              </div>
              <span className="text-gray-500 text-xs shrink-0">↗</span>
            </button>
          </div>

          {}
          <label className="flex items-start gap-3 cursor-pointer group">
            <div className="relative shrink-0 mt-0.5">
              <input
                type="checkbox"
                checked={checked}
                onChange={e => setChecked(e.target.checked)}
                className="sr-only"
              />
              <div className={`w-5 h-5 rounded-md border-2 flex items-center justify-center transition-colors ${
                checked
                  ? 'bg-blue-600 border-blue-600'
                  : 'bg-gray-700 border-gray-500 group-hover:border-gray-400'
              }`}>
                {checked && (
                  <svg className="w-3 h-3 text-white" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={3}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M5 13l4 4L19 7" />
                  </svg>
                )}
              </div>
            </div>
            <span className="text-sm text-gray-300 leading-relaxed">
              I have read and I agree to the{' '}
              <button
                onClick={e => { e.preventDefault(); openUrl('https://egoblockchain.com/terms'); }}
                className="text-blue-400 hover:underline"
              >
                Terms of Service
              </button>{' '}
              and{' '}
              <button
                onClick={e => { e.preventDefault(); openUrl('https://egoblockchain.com/privacy'); }}
                className="text-blue-400 hover:underline"
              >
                Privacy Policy
              </button>
              .
            </span>
          </label>

          {}
          <button
            onClick={onAccept}
            disabled={!checked}
            className="w-full py-3 bg-blue-600 hover:bg-blue-500 disabled:opacity-40 disabled:cursor-not-allowed rounded-xl font-semibold text-sm transition-colors"
          >
            Continue to {appName()}
          </button>

          <p className="text-xs text-gray-500 text-center">
            You must agree to use this software. Your acceptance is stored locally on this device.
          </p>
        </div>
      </div>
    </div>
  );
};

function App() {
  const [termsAgreed, setTermsAgreed] = useState<boolean>(
    () => localStorage.getItem(CONSENT_KEY) === 'true'
  );
  const [wallet,    setWallet]    = useState<WalletInfo | null>(null);
  const [registry,  setRegistry]  = useState<WalletRegistry | null>(null);
  const [loading,   setLoading]   = useState(true);
  const [initError, setInitError] = useState<string | null>(null);
  const [theme, setTheme] = useState<Theme>(() =>
    (localStorage.getItem('ego-theme') as Theme) ?? 'dark'
  );

  const [registered, setRegistered] = useState(false);
  const [generatingKeys, setGeneratingKeys] = useState(false);

  function toggleTheme() {
    setTheme(t => {
      const next = t === 'dark' ? 'light' : 'dark';
      localStorage.setItem('ego-theme', next);
      return next;
    });
  }

  async function loadRegistry() {
    try {
      const reg = await invoke<WalletRegistry>('list_wallets');
      setRegistry(reg);
    } catch (e) {
      console.error('list_wallets failed:', e);
    }
  }

  async function initWallet() {
    if (!wallet) setLoading(true);
    setInitError(null);
    try {
      const cacheReady = await invoke<boolean>('pq_cache_ready').catch(() => true);
      setGeneratingKeys(!cacheReady);
      const info = await invoke<WalletInfo>('init_wallet');
      setWallet(info);
      await loadRegistry();

      const status = await invoke<{ has_pin: boolean; restored?: boolean }>('get_password_status').catch(() => null);
      const done = !!(status?.has_pin && status.restored)
        || localStorage.getItem('ego-registered-account') === 'true'
        || Object.keys(localStorage).some(k => k.startsWith('ego-registered-') && localStorage.getItem(k) === 'true');

      if (done) localStorage.setItem('ego-registered-account', 'true');
      setRegistered(done);
    } catch (e) {
      console.error('init_wallet failed:', e);
      setInitError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => {
    emit('frontend-ready');
    initWallet();

    const unlisten = listen<{ balance_uegoc: number; balance_formatted: string }>(
      'wallet-balance-updated',
      ({ payload }) => {
        setWallet(w => w ? { ...w, balance_uegoc: payload.balance_uegoc, balance_formatted: payload.balance_formatted } : w);
      }
    );
    return () => { unlisten.then(f => f()); };
  }, []);

  useEffect(() => {
    if (!wallet) return;
    invoke('hosting_heartbeat').catch(() => {});
    const id = setInterval(() => {
      invoke('hosting_heartbeat').catch(() => {});
    }, 300_000);
    return () => clearInterval(id);
  }, [wallet?.address]);

  if (!termsAgreed) {
    return (
      <div data-theme={theme} className="App flex flex-col h-screen bg-gray-900">
        <TitleBar />
        <div className="flex-1 overflow-auto">
          <ConsentGate
            onAccept={() => {
              localStorage.setItem(CONSENT_KEY, 'true');
              setTermsAgreed(true);
            }}
          />
        </div>
      </div>
    );
  }

  if (loading) {
    return (
      <div data-theme={theme} className="App flex flex-col h-screen bg-gray-900">
        <TitleBar />
        <div className="flex-1 flex items-center justify-center">
          <div className="text-center space-y-4">
            <div className="text-5xl animate-pulse">{generatingKeys ? '🔑' : '⚡'}</div>
            <div className="text-white font-semibold">Starting {appName()}…</div>
            {generatingKeys
              ? <div className="text-gray-400 text-sm">Generating quantum-safe keys — one-time setup, this may take a minute. Please do not close the app.</div>
              : <div className="text-gray-400 text-sm">Loading wallet…</div>
            }
          </div>
        </div>
      </div>
    );
  }

  if (initError) {
    return (
      <div data-theme={theme} className="App flex flex-col h-screen bg-gray-900">
        <TitleBar />
        <div className="flex-1 flex items-center justify-center p-6">
          <div className="w-full max-w-md bg-gray-800 rounded-2xl border border-red-500/40 p-8 text-center space-y-5">
            <div className="text-5xl">⚠️</div>
            <div className="text-white font-bold text-lg">Wallet Initialisation Failed</div>
            <div className="text-red-400 text-sm bg-red-500/10 rounded-xl px-4 py-3 text-left whitespace-pre-wrap break-words">
              {initError}
            </div>
            <button
              onClick={initWallet}
              className="w-full py-3 bg-blue-600 hover:bg-blue-500 rounded-xl font-semibold text-sm transition-colors"
            >
              Retry
            </button>
          </div>
        </div>
      </div>
    );
  }

  if (!registered && wallet) {
    return (
      <ThemeContext.Provider value={{ theme, toggleTheme }}>
        <WalletContext.Provider
          value={{ wallet, registry, loading, reload: initWallet, reloadRegistry: loadRegistry }}
        >
          <div data-theme={theme} className="App flex flex-col h-screen bg-gray-900">
            <TitleBar />
            <div className="flex-1 overflow-auto">
              <RegistrationFlow
                address={wallet.address}
                onComplete={() => setRegistered(true)}
                onRestored={initWallet}
              />
            </div>
          </div>
        </WalletContext.Provider>
      </ThemeContext.Provider>
    );
  }

  return (
    <ThemeContext.Provider value={{ theme, toggleTheme }}>
      <WalletContext.Provider
        value={{ wallet, registry, loading, reload: initWallet, reloadRegistry: loadRegistry }}
      >
        <GlobalLockScreen>
          <Router>
            <div data-theme={theme} className="App min-h-screen bg-gray-900 text-white">
              <TotpPrompt />
              <SyncBanner />
              <VpnBanner />
              <Routes>
                <Route path="/welcome" element={<WelcomeScreen />} />
                <Route path="/" element={<Layout />}>
                  <Route index element={<Navigate to="/wallet" replace />} />
                  <Route path="wallet"   element={<WalletPage />} />
                  <Route path="egosafe"  element={<EgoSafePage />} />
                  <Route path="coverage" element={<CoveragePage />} />
                  <Route path="storage"  element={<StoragePage />} />
                  <Route path="earnings" element={<EarningsPage />} />
                  <Route path="staking"  element={<StakingPage />} />
                  <Route path="explorer" element={<ExplorerPage />} />
                  <Route path="market"    element={<MarketPage />} />
                  <Route path="settings"   element={<SettingsPage />} />
                  <Route path="messenger"  element={<MessengerPage />} />
                  <Route path="contracts" element={<ContractsPage />} />
                  <Route path="ide"        element={<IDEPage />} />
                  <Route path="governance" element={<GovernancePage />} />
                  <Route path="hosting"    element={<HostingPage />} />
                  <Route path="compute"    element={<ComputePage />} />
                  <Route path="p2p"        element={<P2PPage />} />
                  <Route path="play"       element={<GamePage />} />
                  <Route path="hop"        element={<BlockHopPage />} />
                  <Route path="p2p/trade/:id" element={<TradeRoom />} />
                </Route>
              </Routes>
            </div>
          </Router>
        </GlobalLockScreen>
      </WalletContext.Provider>
    </ThemeContext.Provider>
  );
}

export default App;
