const test = require('node:test');
const assert = require('node:assert');
const hop = require('./blockhop.js');

// Steers for the lowest safe block above the one the ball last bounced on, as the
// bot in BlockHopTests.swift does.
function bot(g) {
  let next = null;
  for (const b of g.blocks) {
    if (b.fading === null && b.y > g.landed - hop.BALL_R + 1 && b.spikes === null) {
      if (next === null || b.y < next.y) next = b;
    }
  }
  return next ? Math.round(next.x) : null;
}

function botRun(seed, limit = 120 * 90) {
  const g = hop.create(seed);
  const runs = [];
  while (g.death === null && g.ticks < limit) {
    const t = bot(g);
    const v = t === null ? -1 : t;
    if (runs.length && runs[runs.length - 1][0] === v) runs[runs.length - 1][1] += 1;
    else runs.push([v, 1]);
    hop.tick(g, t);
  }
  return { g, runs };
}

test('the shared vector: the same run as BlockHopTests.swift on the phone, to the last bit', () => {
  const { g, runs } = botRun(0x00C0FFEE12345678n);
  assert.strictEqual(g.ticks, 2345);
  assert.strictEqual(hop.metres(g), 110);
  assert.strictEqual(g.death, 'bar');
  assert.strictEqual(g.x, 268.64132963455387);
  assert.strictEqual(g.y, 3564.884980050212);
  assert.strictEqual(g.landed, 3377.926646716879);
  assert.strictEqual(g.floor, 3003.2482460668166);
  assert.strictEqual(runs.length, 135);
});

test('a replay of the recorded inputs gives the same run', () => {
  const { g, runs } = botRun(99n);
  const again = hop.replay(99n, runs);
  assert.strictEqual(again.ticks, g.ticks);
  assert.strictEqual(hop.metres(again), hop.metres(g));
  assert.strictEqual(again.death, g.death);
});

test('other inputs on the same seed give another run, and a replay stops at maxTicks', () => {
  const still = hop.replay(99n, [[0, 120 * 60]]);
  assert.notStrictEqual(still.death, null);
  assert.strictEqual(hop.metres(still) < 20, true);
  const cut = hop.replay(99n, [[-1, 1000]], 100);
  assert.strictEqual(cut.ticks, 100);
});

test('SplitMix64 matches the published first outputs for seed 0', () => {
  const r = hop.splitmix(0n);
  assert.strictEqual(r.next(), 0xE220A8397B1DCDAFn);
  assert.strictEqual(r.next(), 0x6E789E6AA1B965F4n);
});

test('runs unpack from the phone\'s bytes', () => {
  const bytes = Buffer.from([0, 0, 2, 11, 0, 3, 0, 0, 1, 105, 1, 1, 201, 0, 172, 2]).toString('base64');
  assert.deepStrictEqual(hop.unpack(bytes), [[-1, 2], [10, 3], [-1, 1], [360, 1], [200, 300]]);
  assert.strictEqual(hop.unpack('not base64!'), null);
  assert.strictEqual(hop.unpack(Buffer.from([1, 0]).toString('base64')), null, 'a cut-off run');
  assert.strictEqual(hop.unpack(Buffer.from([1, 0, 0x80]).toString('base64')), null, 'a cut-off count');
  assert.strictEqual(hop.unpack(bytes, 2), null, 'too many runs');
});
