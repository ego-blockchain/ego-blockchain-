const LEGACY_BEST = 'blockhop.best';

function ownsOldSaves(net: string, who: string): boolean {
  if (!who) return false;
  const key = `nodelink3-owner:${net}`;
  const owner = localStorage.getItem(key);
  if (owner) return owner === who;
  const prefix = `nodelink2-reached:${net}:`;
  if (localStorage.getItem(prefix + who) === null) {
    const played = Object.keys(localStorage)
      .filter(k => k.startsWith(prefix) && k.length > prefix.length)
      .sort((a, b) => (Number(localStorage.getItem(b)) || 0) - (Number(localStorage.getItem(a)) || 0))[0];
    if (played) {
      localStorage.setItem(key, played.slice(prefix.length));
      return false;
    }
  }
  localStorage.setItem(key, who);
  return true;
}

function read(net: string, who: string, key: string, old: string): any {
  try {
    const own = localStorage.getItem(key);
    if (own !== null) return JSON.parse(own);
    const before = localStorage.getItem(old);
    return before !== null && ownsOldSaves(net, who) ? JSON.parse(before) : null;
  } catch {
    return null;
  }
}

const boardKey = (net: string, who: string, day: number, level: number) => `nodelink3:${net}:${who}:${day}:${level}`;
const starsKey = (net: string, who: string, day: number) => `nodelink-practice3:${net}:${who}:${day}`;
const reachedKey = (net: string, who: string) => `nodelink2-reached:${net}:${who}`;
const hopKey = (net: string, who: string) => `blockhop-best:${net}:${who}`;

export function savedBoard(net: string, who: string, day: number, level: number): any {
  return read(net, who, boardKey(net, who, day, level), `nodelink2:${net}:${day}:${level}`);
}

export function saveBoard(net: string, who: string, day: number, level: number, value: unknown) {
  localStorage.setItem(boardKey(net, who, day, level), JSON.stringify(value));
}

export function savedStars(net: string, who: string, day: number): Record<number, number> {
  return read(net, who, starsKey(net, who, day), `nodelink-practice2:${net}:${day}`) || {};
}

export function saveStars(net: string, who: string, day: number, stars: Record<number, number>) {
  localStorage.setItem(starsKey(net, who, day), JSON.stringify(stars));
}

export function savedReached(net: string, who: string, today: number): number {
  const own = localStorage.getItem(reachedKey(net, who));
  if (own !== null) return Number(own) || 0;
  let best = 0;
  for (let day = today - 30; day <= today; day++) {
    for (const id of Object.keys(savedStars(net, who, day))) best = Math.max(best, Number(id) + 1 || 0);
  }
  return best;
}

export function saveReached(net: string, who: string, level: number) {
  ownsOldSaves(net, who);
  localStorage.setItem(reachedKey(net, who), String(level));
}

export function savedHopBest(net: string, who: string): number {
  const own = localStorage.getItem(hopKey(net, who));
  if (own !== null) return Number(own) || 0;
  const before = net === 'testnet' ? Number(localStorage.getItem(LEGACY_BEST)) || 0 : 0;
  return before > 0 && ownsOldSaves(net, who) ? before : 0;
}

export function saveHopBest(net: string, who: string, metres: number) {
  localStorage.setItem(hopKey(net, who), String(metres));
}
