'use server';

export async function failingAction(listingId: string): Promise<void> {
  throw new Error(`server action could not publish ${listingId}`);
}
