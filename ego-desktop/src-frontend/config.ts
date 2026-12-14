import { isMainnet } from './lib/network';
export const RELAY_P2P       = '/dns4/EgoRelay.egoblockchain.com/tcp/4001/p2p/12D3KooWPj6m7jzmVyMh1zWrsoux3YiVs9j2HwsjrFXzDcqAGGz4';
export const rpcUrl = (): string => (isMainnet() ? 'https://rpc-mainnet.egoblockchain.com' : 'https://rpc.egoblockchain.com');
export const explorerUrl = (): string => (isMainnet() ? 'https://egoblockchain.com/egoscan-mainnet' : 'https://egoblockchain.com/egoscan');
export const txUrl = (hash: string, height?: number | null) =>
  `${explorerUrl()}?tx=${encodeURIComponent(hash)}${height != null ? `&h=${height}` : ''}`;
export const blockUrl = (height: number) => `${explorerUrl()}?block=${height}`;
export const addressUrl = (address: string) => `${explorerUrl()}?address=${encodeURIComponent(address)}`;
export const searchUrl = (q: string) => `${explorerUrl()}?q=${encodeURIComponent(q)}`;
export const BOOTSTRAP_PEER  = '/dns4/rpc.egoblockchain.com/tcp/9000/p2p/12D3KooWMNRh7dJePAgtaZiwFCTisevVJQ5E52SpPqQqUPbHpJ72';
