import assert from 'node:assert/strict';
import test from 'node:test';

import { createLatestRequest } from '../src/utils/latestRequest.ts';

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

test('ignores stale responses when requests resolve out of order', async () => {
    const tracker = createLatestRequest();
    let results = [];

    const first = deferred();
    const isFirstCurrent = tracker.begin();
    const p1 = first.promise.then((res) => {
        if (isFirstCurrent()) results = res;
    });

    const second = deferred();
    const isSecondCurrent = tracker.begin();
    const p2 = second.promise.then((res) => {
        if (isSecondCurrent()) results = res;
    });

    // Second resolves first
    second.resolve(['nova']);
    await p2;
    assert.deepEqual(results, ['nova']);

    // First resolves late and must not overwrite
    first.resolve(['antiga']);
    await p1;
    assert.deepEqual(results, ['nova']);
});

test('invalidates in-flight request when query is cleared or scope changes', async () => {
    const tracker = createLatestRequest();
    let results = ['inicial'];

    const req = deferred();
    const isCurrent = tracker.begin();
    const p = req.promise.then((res) => {
        if (isCurrent()) results = res;
    });

    tracker.invalidate();
    req.resolve(['obsoleta']);
    await p;
    assert.deepEqual(results, ['inicial']);
});

test('keeps searching true until both concurrent searches settle even if one fails', async () => {
    const tracker = createLatestRequest();
    let searching = true;
    let items = [];
    let content = [];

    const itemsDef = deferred();
    const contentDef = deferred();
    const isCurrent = tracker.begin();

    const p1 = itemsDef.promise
        .then((res) => {
            if (isCurrent()) items = res;
        })
        .catch(() => {
            if (isCurrent()) items = [];
        });
    const p2 = contentDef.promise
        .then((res) => {
            if (isCurrent()) content = res;
        })
        .catch(() => {
            if (isCurrent()) content = [];
        });
    const all = Promise.allSettled([p1, p2]).then(() => {
        if (isCurrent()) searching = false;
    });

    itemsDef.reject(new Error('falha'));
    await p1;
    assert.equal(searching, true);

    contentDef.resolve(['trecho']);
    await all;
    assert.equal(searching, false);
    assert.deepEqual(items, []);
    assert.deepEqual(content, ['trecho']);
});
