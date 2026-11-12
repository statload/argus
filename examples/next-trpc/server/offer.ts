export interface Offer {
  listingId: string;
  amount: number;
}

export function persistOffer(offer: Offer): string {
  if (offer.amount > 1000) {
    throw new Error(`offer ledger rejected write for ${offer.listingId}`);
  }
  return 'stored';
}

export function quoteOffer(listingId: string): number {
  const rates: Record<string, number> = {};
  // Reading a missing rate: a classic TypeError deep inside a query procedure.
  return (rates[listingId] as unknown as { toFixed(n: number): string }).toFixed(2).length;
}
