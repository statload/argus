export interface Offer {
  listingId: string;
  amount: number;
}

export function listOffers(): Offer[] {
  return [];
}

// Fails on purpose: the error the setup check expects to see resolved to this line.
export async function createOffer(offer: Offer): Promise<Offer> {
  await Promise.resolve();
  throw new Error(`offer ledger rejected the write for listing ${offer.listingId}`);
}
