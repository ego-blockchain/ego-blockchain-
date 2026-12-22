const MUTE_KEY = 'nodelink-muted';

let ctx: AudioContext | null = null;

function audio(): AudioContext | null {
  if (localStorage.getItem(MUTE_KEY) === '1') return null;
  try {
    if (!ctx) ctx = new AudioContext();
    if (ctx.state === 'suspended') ctx.resume();
    return ctx;
  } catch {
    return null;
  }
}

function tone(freq: number, start: number, length: number, volume: number, type: OscillatorType = 'sine') {
  const a = audio();
  if (!a) return;
  const t = a.currentTime + start;
  const osc = a.createOscillator();
  const gain = a.createGain();
  osc.type = type;
  osc.frequency.setValueAtTime(freq, t);
  gain.gain.setValueAtTime(0.0001, t);
  gain.gain.exponentialRampToValueAtTime(volume, t + 0.01);
  gain.gain.exponentialRampToValueAtTime(0.0001, t + length);
  osc.connect(gain).connect(a.destination);
  osc.start(t);
  osc.stop(t + length + 0.02);
}

export const sound = {
  muted: () => localStorage.getItem(MUTE_KEY) === '1',
  setMuted: (m: boolean) => localStorage.setItem(MUTE_KEY, m ? '1' : '0'),
  tap: () => tone(520, 0, 0.05, 0.05, 'triangle'),
  online: (n: number) => tone(660 * Math.pow(2, Math.min(n, 12) / 12), 0, 0.18, 0.08),
  solved: () => [523, 659, 784, 1047].forEach((f, i) => tone(f, i * 0.09, 0.35, 0.09)),
  star: (i: number) => tone([880, 1109, 1319][i] || 1319, 0, 0.25, 0.07, 'triangle'),
};
