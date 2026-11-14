import { describe, expect, it } from 'vitest';
import { suspectLabel } from '../lib/plain';

describe('suspectLabel', () => {
  it('says "the failing function" only when its extent was read from the source', () => {
    expect(suspectLabel('function_overlap', 'function_extent')).toBe('Changed the failing function');
    // Line proximity, or an answer from before the basis existed, is only "near".
    expect(suspectLabel('function_overlap', 'line_proximity')).toBe('Changed lines near it');
    expect(suspectLabel('function_overlap')).toBe('Changed lines near it');
    expect(suspectLabel('line_overlap', 'function_extent')).toBe('Changed the failing line');
  });
});
