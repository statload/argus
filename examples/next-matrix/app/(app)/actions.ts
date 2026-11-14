'use server';
import { saveDraft } from '../../lib/server-sites';

export async function saveDraftAction(id: string): Promise<void> {
  await saveDraft(id);
}
