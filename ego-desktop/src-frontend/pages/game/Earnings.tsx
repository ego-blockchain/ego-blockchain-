import React from 'react';

export interface EarnItem {
  big: string;
  small: string;
}

export default function Earnings({ items, foot, off }: { items: EarnItem[]; foot: string; off?: string | null }) {
  return (
    <div className="rounded-2xl p-4 text-left" style={{ background: 'linear-gradient(180deg, rgba(182,243,106,.13), rgba(94,234,212,.05))', border: '1px solid rgba(182,243,106,.38)' }}>
      <div className="text-[11px] tracking-[.25em] text-lime-300 font-bold">WHAT YOU CAN EARN</div>
      {off ? (
        <div className="mt-2 text-sm text-amber-200">{off}</div>
      ) : (
        <>
          <div className="mt-3 grid grid-cols-3 gap-2">
            {items.map((it, i) => (
              <div key={i} className="rounded-xl bg-black/25 px-2.5 py-2">
                <div className="text-[15px] font-black text-white tabular-nums leading-tight">{it.big}</div>
                <div className="text-[11px] text-[#9fb8ab] leading-snug mt-0.5">{it.small}</div>
              </div>
            ))}
          </div>
          <div className="mt-3 text-[11px] text-[#7d968a] leading-snug">{foot}</div>
        </>
      )}
    </div>
  );
}
