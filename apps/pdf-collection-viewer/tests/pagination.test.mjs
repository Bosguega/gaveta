import assert from 'node:assert/strict';
import test from 'node:test';

import { findItemPage } from '../src/utils/pagination.ts';

const sampleItems = Array.from({ length: 120 }, (_, i) => ({ id: i + 100 }));

test('calculates 1-based page number for items across pages', () => {
    assert.equal(findItemPage(sampleItems, 100, 48), 1);
    assert.equal(findItemPage(sampleItems, 147, 48), 1);
    assert.equal(findItemPage(sampleItems, 148, 48), 2);
    assert.equal(findItemPage(sampleItems, 195, 48), 2);
    assert.equal(findItemPage(sampleItems, 196, 48), 3);
    assert.equal(findItemPage(sampleItems, 219, 48), 3);
});

test('returns null when item is missing or itemsPerPage is invalid', () => {
    assert.equal(findItemPage(sampleItems, 9999, 48), null);
    assert.equal(findItemPage([], 100, 48), null);
    assert.equal(findItemPage(sampleItems, 100, 0), null);
    assert.equal(findItemPage(sampleItems, 100, -10), null);
});
