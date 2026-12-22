import assert from 'node:assert/strict';
import test from 'node:test';

import { findQuickLookIndex, stepQuickLookItemId } from '../src/utils/quickLook.ts';

const items = [{ id: 10 }, { id: 20 }, { id: 30 }, { id: 40 }];

test('finds index by item ID across the full filtered list', () => {
    assert.equal(findQuickLookIndex(items, 10), 0);
    assert.equal(findQuickLookIndex(items, 30), 2);
    assert.equal(findQuickLookIndex(items, 999), -1);
    assert.equal(findQuickLookIndex(items, null), -1);
});

test('steps forward and backward respecting boundaries', () => {
    assert.equal(stepQuickLookItemId(items, 10, -1), 10);
    assert.equal(stepQuickLookItemId(items, 10, 1), 20);
    assert.equal(stepQuickLookItemId(items, 40, 1), 40);
    assert.equal(stepQuickLookItemId(items, 40, -1), 30);
});

test('returns null when current item was removed from the list', () => {
    const afterRemoval = [{ id: 10 }, { id: 30 }, { id: 40 }];
    assert.equal(findQuickLookIndex(afterRemoval, 20), -1);
    assert.equal(stepQuickLookItemId(afterRemoval, 20, 1), null);
});
