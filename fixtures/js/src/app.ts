import { validateOffer, type Offer } from "./offer";

function submitOffer(offer: Offer): string {
  validateOffer(offer);
  return "submitted";
}

export function run(): void {
  try {
    submitOffer({ listingId: "L-42", amount: 5000 });
  } catch (err) {
    // Print the generated stack so the fixture records real minified coordinates.
    console.log(JSON.stringify({ name: (err as Error).name, message: (err as Error).message, stack: (err as Error).stack }));
  }
}

run();
