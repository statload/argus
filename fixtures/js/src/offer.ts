export interface Offer {
  listingId: string;
  amount: number;
}

export class OfferLimitError extends Error {
  code = "OFFER_LIMIT";
  constructor(message: string) {
    super(message);
    this.name = "OfferLimitError";
  }
}

export function validateOffer(offer: Offer): void {
  if (offer.amount > 1000) {
    throw new OfferLimitError(`Offer for listing ${offer.listingId} exceeds the limit`);
  }
}
