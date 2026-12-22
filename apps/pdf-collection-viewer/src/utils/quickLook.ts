/**
 * Finds the 0-based index of `itemId` inside `items`, or `-1` when not found.
 */
export function findQuickLookIndex<T extends { id: number }>(
    items: readonly T[],
    itemId: number | null,
): number {
    if (itemId === null) {
        return -1;
    }
    return items.findIndex((item) => item.id === itemId);
}

/**
 * Computes the next item ID when stepping backward (`-1`) or forward (`1`)
 * from `currentItemId`, clamping at the boundaries. Returns `null` if the
 * current item is no longer present in `items`.
 */
export function stepQuickLookItemId<T extends { id: number }>(
    items: readonly T[],
    currentItemId: number,
    delta: -1 | 1,
): number | null {
    const index = findQuickLookIndex(items, currentItemId);
    if (index < 0) {
        return null;
    }
    const nextIndex = index + delta;
    if (nextIndex < 0 || nextIndex >= items.length) {
        return currentItemId;
    }
    return items[nextIndex].id;
}
