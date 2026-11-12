export interface Listing {
  title: string;
}

export async function loadListing(id: string): Promise<Listing> {
  await Promise.resolve();
  throw new Error(`listing ${id} could not be loaded from the database`);
}
