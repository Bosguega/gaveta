/**
 * Returns the 1-based page number containing `targetId` within `items`,
 * or `null` when the item is not present or `itemsPerPage` is invalid.
 */
export function findItemPage<T extends { id: number }>(
    items: readonly T[],
    targetId: number,
    itemsPerPage: number,
): number | null {
    if (itemsPerPage <= 0) {
        return null;
    }
    const index = items.findIndex((item) => item.id === targetId);
    if (index < 0) {
        return null;
    }
    return Math.floor(index / itemsPerPage) + 1;
}
