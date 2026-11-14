import type { ReactNode } from 'react';

function Svg({ children, size = 14 }: { children: ReactNode; size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" focusable="false">
      {children}
    </svg>
  );
}

export function ArgusMark({ size = 22 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 32 32" aria-hidden="true" focusable="false">
      <path d="M3 16c3.400-5.600 7.700-8.400 13-8.400S25.600 10.400 29 16c-3.400 5.600-7.700 8.400-13 8.400S6.400 21.600 3 16z" fill="none" stroke="currentColor" strokeWidth="2.400" strokeLinejoin="round" />
      <circle cx="16" cy="16" r="4.200" fill="currentColor" />
    </svg>
  );
}

const KIND_ICONS: Record<string, ReactNode> = {
  navigation: <><path d="M3 8h9" /><path d="M8.500 4.500 12 8l-3.500 3.500" /></>,
  network: <><path d="M5 3v10" /><path d="M2.500 5.500 5 3l2.500 2.500" /><path d="M11 13V3" /><path d="M8.500 10.500 11 13l2.500-2.500" /></>,
  domain: <path d="M8 2.500 13.500 8 8 13.500 2.500 8z" />,
  lifecycle: <><path d="M8 2.500v5" /><path d="M4.600 4.800a4.800 4.800 0 1 0 6.800 0" /></>,
  session: <><circle cx="8" cy="8" r="5.500" /><path d="M8 5v3l2 1.500" /></>,
  error: <><path d="M8 2.500 14 13H2z" /><path d="M8 6.500v3" /><path d="M8 11.300v.2" /></>,
  crash: <><path d="M9 1.500 4 9h3.500L6.500 14.500 12 6.500H8.500z" /></>,
  span: <><path d="M2.500 4.500h7" /><path d="M5 8h8.500" /><path d="M3.500 11.500h5" /></>,
  health: <path d="M1.500 8h3l1.500-4 3 8 1.500-4h4" />,
};

export function KindIcon({ kind }: { kind: string }) {
  return <Svg>{KIND_ICONS[kind] ?? <circle cx="8" cy="8" r="2.500" />}</Svg>;
}

export const NAV_ICONS = {
  issues: <Svg size={16}><path d="M8 2.500 14 13H2z" /><path d="M8 6.500v3" /><path d="M8 11.300v.2" /></Svg>,
  sessions: <Svg size={16}><path d="M4 2.500v11" /><circle cx="4" cy="4.500" r="1.300" fill="currentColor" /><circle cx="4" cy="11.500" r="1.300" fill="currentColor" /><path d="M7.500 4.500h6" /><path d="M7.500 8h4" /><path d="M7.500 11.500h6" /></Svg>,
  releases: <Svg size={16}><path d="M2.500 8.500 8 3h5v5l-5.500 5.500z" /><circle cx="10.500" cy="5.500" r="0.800" fill="currentColor" /></Svg>,
  vitals: <Svg size={16}><path d="M2.500 11.500a5.500 5.500 0 0 1 11 0" /><path d="M8 11.500 10.500 7" /><circle cx="8" cy="11.500" r="0.800" fill="currentColor" /></Svg>,
  dependencies: <Svg size={16}><rect x="2" y="2.500" width="4.500" height="4" rx="1" /><rect x="9.500" y="9.500" width="4.500" height="4" rx="1" /><path d="M4.250 6.500v2.500a2 2 0 0 0 2 2h3.250" /></Svg>,
  monitors: <Svg size={16}><circle cx="8" cy="8.500" r="5" /><path d="M8 6v2.500l1.800 1.200" /><path d="M6.500 1.500h3" /></Svg>,
  alerts: <Svg size={16}><path d="M4 11V7.500a4 4 0 0 1 8 0V11l1.200 1.500H2.800z" /><path d="M6.800 14.200h2.400" /></Svg>,
  health: <Svg size={16}><path d="M1.500 8h3l1.500-4 3 8 1.500-4h4" /></Svg>,
  flows: <Svg size={16}><circle cx="3.500" cy="4" r="1.500" /><circle cx="12.500" cy="12" r="1.500" /><path d="M5 4h4.500a2 2 0 0 1 0 4h-3a2 2 0 0 0 0 4H11" /></Svg>,
  outcomes: <Svg size={16}><circle cx="3.500" cy="8" r="1.500" /><path d="M5 8h3.500" /><path d="m9 5.500 1.800 2.500L9 10.500" /><path d="m11.300 10.800 1 1 2-2.400" /></Svg>,
  intake: <Svg size={16}><path d="M2.500 3h11l-4 5v4.500l-3 1.500V8z" /></Svg>,
  noise: <Svg size={16}><path d="M2 9.500h2l1.500-4 2 7 2-9 1.500 6H14" /></Svg>,
  processing: <Svg size={16}><rect x="2" y="3" width="12" height="3.500" rx="1" /><rect x="2" y="9.500" width="12" height="3.500" rx="1" /><path d="M4.500 4.750h.1" /><path d="M4.500 11.250h.1" /></Svg>,
};
