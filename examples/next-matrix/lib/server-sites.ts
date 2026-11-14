// Server-side failure sites. scripts/next-matrix/matrix.json locates each expected source line by
// the text of its message, so these lines may move.

export async function loadRecord(id: string): Promise<{ title: string }> {
  await Promise.resolve();
  throw new Error(`matrix rsc: record ${id} could not be loaded`);
}

export function quoteFee(amount: number): number {
  if (amount < 0) throw new RangeError('matrix route: fee amount must not be negative');
  return amount * 0.05;
}

export async function saveDraft(id: string): Promise<void> {
  await Promise.resolve();
  throw new Error(`matrix action: draft ${id} could not be saved`);
}

export async function loadLateSection(): Promise<string> {
  await new Promise((r) => setTimeout(r, 150));
  throw new Error('matrix stream: late section failed after the shell was sent');
}

export function readEdgeRegion(header: string | null): string {
  if (!header) throw new Error('matrix edge route: region header missing');
  return header;
}

export function readEdgeLocale(header: string | null): string {
  if (!header) throw new Error('matrix edge page: locale header missing');
  return header;
}
