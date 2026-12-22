import React from 'react';
import { Level, degree } from './nodelink';

const ARMS: Record<number, [number, number]> = { 1: [50, 0], 2: [100, 50], 4: [50, 100], 8: [0, 50] };

interface Props {
  level: Level;
  turns: number[];
  dist: number[];
  solved: boolean;
  wave: number;
  onTap: (i: number) => void;
}

function Cables({ mask, on }: { mask: number; on: boolean }) {
  const arms = [1, 2, 4, 8].filter(b => mask & b).map(b => ARMS[b]);
  return (
    <>
      {arms.map(([x, y], k) => (
        <line key={`o${k}`} x1={50} y1={50} x2={x} y2={y} stroke={on ? '#1f3a18' : '#18211d'} strokeWidth={26} strokeLinecap="round" />
      ))}
      <g filter={on ? 'url(#nl-glow)' : undefined}>
        {arms.map(([x, y], k) => (
          <line key={`i${k}`} x1={50} y1={50} x2={x} y2={y} stroke={on ? '#b6f36a' : '#34443c'} strokeWidth={11} strokeLinecap="round" />
        ))}
        <circle cx={50} cy={50} r={on ? 10 : 9} fill={on ? '#b6f36a' : '#34443c'} />
      </g>
      {on && arms.map(([x, y], k) => (
        <line key={`f${k}`} className="nl-flow" x1={50} y1={50} x2={x} y2={y} stroke="#f4ffe0" strokeWidth={3.5} strokeLinecap="round" strokeDasharray="5 13" opacity={0.85} />
      ))}
    </>
  );
}

function Computer({ on }: { on: boolean }) {
  return (
    <g pointerEvents="none">
      <rect x={27} y={29} width={46} height={33} rx={7} fill="#0b120f" stroke={on ? '#5eead4' : '#3a4a43'} strokeWidth={3} />
      <rect x={32} y={34} width={36} height={23} rx={3} fill={on ? 'url(#nl-screen)' : '#121b17'} />
      {on && <rect className="nl-scan" x={32} y={34} width={36} height={5} rx={2} fill="#e6fffb" opacity={0.35} />}
      <rect x={45} y={62} width={10} height={6} fill={on ? '#2dd4bf' : '#2c3a34'} />
      <rect x={36} y={67} width={28} height={5} rx={2.5} fill={on ? '#2dd4bf' : '#2c3a34'} />
      {on && <circle className="nl-blink" cx={64} cy={39} r={2.6} fill="#f0fdfa" />}
    </g>
  );
}

function Core({ on }: { on: boolean }) {
  return (
    <g pointerEvents="none">
      <circle className="nl-pulse" cx={50} cy={50} r={36} fill="none" stroke="#b6f36a" strokeWidth={2.5} opacity={0.55} />
      <circle cx={50} cy={50} r={27} fill="url(#nl-core)" filter="url(#nl-glow)" />
      <path d="M50 35 L63 42.5 L63 57.5 L50 65 L37 57.5 L37 42.5 Z" fill="#0a1208" opacity={on ? 0.9 : 0.75} />
      <path d="M45 44 h11 M45 50 h9 M45 56 h11 M45 44 v12" stroke="#b6f36a" strokeWidth={3} strokeLinecap="round" fill="none" />
    </g>
  );
}

export default function Board({ level, turns, dist, solved, wave, onTap }: Props) {
  const { w, h } = level;
  return (
    <svg viewBox={`-6 -6 ${w * 100 + 12} ${h * 100 + 12}`} className="nl-board" style={{ width: '100%', height: 'auto', display: 'block', touchAction: 'manipulation' }}>
      <defs>
        <filter id="nl-glow" x="-60%" y="-60%" width="220%" height="220%">
          <feGaussianBlur stdDeviation="3.5" result="b" />
          <feMerge>
            <feMergeNode in="b" />
            <feMergeNode in="SourceGraphic" />
          </feMerge>
        </filter>
        <radialGradient id="nl-core" cx="40%" cy="35%" r="70%">
          <stop offset="0%" stopColor="#f6ffe0" />
          <stop offset="45%" stopColor="#b6f36a" />
          <stop offset="100%" stopColor="#3f6212" />
        </radialGradient>
        <linearGradient id="nl-screen" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#99f6e4" />
          <stop offset="100%" stopColor="#14b8a6" />
        </linearGradient>
      </defs>
      {level.tiles.map((mask, i) => {
        const x = (i % w) * 100;
        const y = Math.floor(i / w) * 100;
        const on = dist[i] >= 0;
        const leaf = degree(mask) === 1 && i !== level.hub;
        return (
          <g
            key={`${level.id}-${i}`}
            transform={`translate(${x},${y})`}
            className={`nl-cell${solved ? '' : ' nl-live'}`}
            onPointerDown={e => {
              e.preventDefault();
              onTap(i);
            }}
          >
            <rect x={4} y={4} width={92} height={92} rx={18} className={on ? 'nl-tile nl-tile-on' : 'nl-tile'} />
            <g
              key={`w${wave}`}
              className={solved && wave > 0 ? 'nl-wave' : undefined}
              style={{ animationDelay: `${Math.max(dist[i], 0) * 55}ms` }}
            >
              <g
                style={{
                  transform: `rotate(${turns[i] * 90}deg)`,
                  transformBox: 'fill-box',
                  transformOrigin: 'center',
                  transition: 'transform 170ms cubic-bezier(.3,1.45,.55,1)',
                }}
              >
                <rect x={0} y={0} width={100} height={100} fill="transparent" />
                <Cables mask={mask} on={on} />
              </g>
              {i === level.hub && <Core on={solved} />}
              {leaf && <Computer on={on} />}
            </g>
          </g>
        );
      })}
    </svg>
  );
}
