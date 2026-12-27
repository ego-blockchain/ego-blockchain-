import { invoke } from '@tauri-apps/api/tauri';

export interface NetworkInfo {
  name: 'testnet' | 'mainnet';
  chain_id: number;
  hrp: string;
  addr_prefix: string;
}

let current: NetworkInfo = { name: 'testnet', chain_id: 1, hrp: 'egot', addr_prefix: 'egot1' };

export async function loadNetwork(): Promise<void> {
  try {
    current = await invoke<NetworkInfo>('network_info');
  } catch {
    return;
  }
}

export const network = (): NetworkInfo => current;
export const isMainnet = (): boolean => current.name === 'mainnet';
export const appName = (): string => (isMainnet() ? 'Ego Desktop' : 'Ego Desktop Testnet');
export const addrPrefix = (): string => current.addr_prefix;
export const sysAddr = (rest: string): string => current.addr_prefix + rest;
export const isOwnAddress = (s: string): boolean => s.startsWith(current.addr_prefix);
