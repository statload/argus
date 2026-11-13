/**
 * Candidate business flows. A GUESS from procedure names only: a mutation whose name reads like a
 * core business action (create / submit / pay / book …, also the Turkish stems) outside admin and
 * ops routers. Never applied on its own: setup instruments a flow only when the user names it.
 */
export interface FlowSuggestion {
  procedure: string;
  file: string;
  line: number;
  /** Always true: these are guesses from names, not facts about the business. */
  guess: true;
  reason: string;
  score: number;
}

/** Starting a business transaction weighs more than undoing one. */
const PRIMARY = new Set(['create', 'submit', 'place', 'publish', 'pay', 'checkout', 'purchase', 'buy', 'book', 'reserve', 'order', 'bid', 'olustur', 'gonder', 'ode', 'yayinla', 'satin']);
const ACTIONS = [
  'create', 'submit', 'place', 'publish', 'confirm', 'accept', 'approve', 'pay', 'checkout', 'purchase', 'buy', 'book', 'reserve',
  'order', 'bid', 'signup', 'register', 'subscribe', 'transfer', 'withdraw', 'deposit', 'refund', 'cancel', 'complete', 'start',
  // Turkish stems (ASCII as identifiers are written): oluştur, gönder, öde, onayla, kabul, yayınla, iptal, rezerve, satın al, başlat
  'olustur', 'gonder', 'ode', 'onayla', 'kabul', 'yayinla', 'iptal', 'rezerve', 'satin', 'baslat', 'tamamla',
];
const DOMAIN = ['offer', 'order', 'payment', 'checkout', 'listing', 'booking', 'reservation', 'invoice', 'subscription', 'cart', 'escrow', 'teklif', 'ilan', 'odeme', 'siparis', 'rezervasyon'];
const EXCLUDED = /(^|\.)(admin|ops|internal|debug|dev|test|health|.*Admin)(\.|$)/i;

/** camelCase / snake / kebab words of a name, lower case. */
const words = (name: string): string[] => name.replace(/([a-z0-9])([A-Z])/g, '$1 $2').split(/[\s_\-.]+/).filter(Boolean).map((w) => w.toLowerCase());

export function suggestFlows(procedures: { path: string; type: string; file: string; line: number }[], limit = 5): FlowSuggestion[] {
  const out: FlowSuggestion[] = [];
  for (const p of procedures) {
    if (p.type !== 'mutation' || EXCLUDED.test(p.path)) continue;
    const segments = p.path.split('.');
    const last = words(segments[segments.length - 1]!);
    const action = ACTIONS.find((a) => last[0] === a || (last.length === 1 && last[0]!.startsWith(a)));
    if (!action) continue;
    const domain = DOMAIN.find((d) => p.path.toLowerCase().includes(d));
    const score = 2 + (PRIMARY.has(action) ? 2 : 0) + (domain ? 2 : 0) + (segments.length <= 2 ? 1 : 0) + (last.length === 1 ? 1 : 0);
    out.push({
      procedure: p.path,
      file: p.file,
      line: p.line,
      guess: true,
      reason: `mutation; its name starts with "${action}"${domain ? `; the path mentions "${domain}"` : ''}`,
      score,
    });
  }
  return out.sort((a, b) => b.score - a.score || a.procedure.localeCompare(b.procedure)).slice(0, limit);
}
