// node --test .github/top-requests.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';
import { MAX_LISTED, namedIn, rank, render, sameList } from './top-requests.mjs';

const open = (number, thumbs, ...labels) => ({ number, open: true, labels, thumbs, duplicateOf: null });
const closed = (number, thumbs, duplicateOf = null) => ({ number, open: false, labels: [], thumbs, duplicateOf });
const votes = (issues) => Object.fromEntries(rank(issues).map((issue) => [issue.number, issue.votes]));

test('a duplicate counts once, plus its own thumbs', () => {
  assert.deepEqual(votes([open(1, 3), closed(2, 0, 1), closed(3, 2, 1)]), { 1: 7 });
});

test('a duplicate of a duplicate counts for the one at the end', () => {
  assert.deepEqual(votes([open(1, 2), closed(2, 6, 1), closed(3, 1, 2)]), { 1: 11 });
});

test('duplicates that point at each other count for nobody', () => {
  assert.deepEqual(votes([open(1, 5), closed(2, 9, 3), closed(3, 9, 2), closed(4, 9, 4)]), { 1: 5 });
});

test('a duplicate of something that is not an issue is ignored', () => {
  assert.deepEqual(votes([open(1, 5), closed(2, 9, 999)]), { 1: 5 });
});

test('bugs, closed issues, the list itself and anything under three votes are left out', () => {
  assert.deepEqual(votes([open(1, 9, 'bug'), closed(2, 9), open(1716, 9), open(4, 2), open(5, 3)]), { 5: 3 });
});

test('most votes first, the older issue first on a tie', () => {
  const ranked = rank([open(9, 6), open(3, 6), open(4, 8)]);
  assert.deepEqual(ranked.map((issue) => issue.number), [4, 3, 9]);
});

test('the list stops at its limit', () => {
  const many = Array.from({ length: MAX_LISTED + 5 }, (_, i) => open(i + 1, 10));
  assert.equal(rank(many).length, MAX_LISTED);
});

const owner = (body) => ({ author_association: 'OWNER', body });
const reader = (body) => ({ author_association: 'NONE', body });

test('without a link, the maintainer\'s last comment that names an issue says which', () => {
  assert.equal(namedIn([owner('重复，在 #471 追踪')]), 471);
  assert.equal(namedIn([owner('see #1'), owner('Duplicate of #623. Already in 0.13.0-rc.2.'), owner('Thanks!')]), 623);
  assert.equal(namedIn([owner('第 1 点在 #478 跟进，第 2 点在 #375 跟进。')]), 478);
});

test('a later comment about something else does not change which', () => {
  assert.equal(namedIn([owner('Duplicate of #500.'), owner('Hiding Home sections is tracked in #1551.')]), 500);
});

test('what others write, links and colors name nothing', () => {
  assert.equal(namedIn([reader('same as #5')]), null);
  assert.equal(namedIn([owner('https://example.com/#12 and #1a2b3c and zed#7')]), null);
  assert.equal(namedIn([]), null);
});

test('the text lists the numbers with their votes and status', () => {
  const body = render(rank([open(65, 22), open(500, 12, 'planned'), open(271, 11)]), '2026-12-15');
  assert.match(body, /^1\. #65 \(22\) · Preview available/m);
  assert.match(body, /^2\. #500 \(12\) · Planned/m);
  assert.match(body, /^3\. #271 \(11\)$/m);
  assert.match(body, /\*Updated 2026-12-15\*/);
});

test('a new date alone is not a change; a new vote is', () => {
  const list = [open(65, 22), open(271, 11)];
  const today = render(rank(list), '2026-12-15');
  assert.ok(sameList(today.replace(/\n/g, '\r\n'), render(rank(list), '2026-12-16')));
  assert.ok(!sameList(today, render(rank([open(65, 23), open(271, 11)]), '2026-12-15')));
});
