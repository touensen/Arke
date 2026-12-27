// Rewrites the pinned "Most requested features" issue. Run every two hours by
// .github/workflows/top-requests.yml; the issue is left alone when the list hasn't changed, so its
// edit history and date only move when the ranking does.
//
// An open issue's votes are its own 👍, plus one for every issue closed as its duplicate and that
// duplicate's 👍: many people open a new issue rather than vote on the one that's there. Nothing
// here decides what is a duplicate; that's done by hand when the issue is closed.
//
// Bugs aren't ranked. They get fixed on their own schedule, not by votes.

import { pathToFileURL } from 'node:url';
import { all, github } from './close-stale.mjs';

/** The pinned issue this writes to. */
const PINNED = 1716;
export const MIN_VOTES = 3;
export const MAX_LISTED = 20;
const MAINTAINERS = ['OWNER', 'MEMBER', 'COLLABORATOR'];
const PLANNED = 'Planned / 已排入计划';
/** What to say instead of "Planned" where the label can't tell the whole story. */
const STATUS = new Map([[65, 'Preview available / 已有预览版']]);

/** The issue a closed duplicate points to when GitHub has no link for it: the first one named in the
 * maintainer's last comment calling it a duplicate ("Duplicate of #12."), or else in their last
 * comment that names any. */
export function namedIn(comments) {
  const named = comments
    .filter((comment) => MAINTAINERS.includes(comment.author_association))
    .map(({ body }) => ({ body: body ?? '', number: /(?<![\w/])#(\d+)\b/.exec(body ?? '')?.[1] }))
    .filter(({ number }) => number);
  const said = named.findLast(({ body }) => /duplicate of|重复|重複/i.test(body)) ?? named.at(-1);
  return said ? Number(said.number) : null;
}

/** The open requests with enough votes, most first.
 *
 * `issues` are all of them: `{ number, open, labels, thumbs, duplicateOf }`, where `duplicateOf` is
 * set only on the ones closed as a duplicate. */
export function rank(issues) {
  const byNumber = new Map(issues.map((issue) => [issue.number, issue]));
  const votes = new Map(issues.map((issue) => [issue.number, issue.thumbs]));
  for (const issue of issues) {
    if (!issue.duplicateOf) continue;
    // A duplicate of a duplicate counts for the one at the end.
    const seen = new Set([issue.number]);
    let target = issue.duplicateOf;
    while (byNumber.get(target)?.duplicateOf && !seen.has(target)) {
      seen.add(target);
      target = byNumber.get(target).duplicateOf;
    }
    if (votes.has(target) && !seen.has(target)) votes.set(target, votes.get(target) + 1 + issue.thumbs);
  }
  return issues
    .filter((issue) => issue.open && issue.number !== PINNED && !issue.labels.includes('bug'))
    .map((issue) => ({ number: issue.number, votes: votes.get(issue.number), planned: issue.labels.includes('planned') }))
    .filter((issue) => issue.votes >= MIN_VOTES)
    .sort((a, b) => b.votes - a.votes || a.number - b.number)
    .slice(0, MAX_LISTED);
}

/** The pinned issue's text. GitHub shows each issue's current title next to its number. */
export function render(ranked, date) {
  const rows = ranked.map(({ number, votes, planned }, index) => {
    const status = STATUS.get(number) ?? (planned ? PLANNED : null);
    return `${index + 1}. #${number} (${votes})${status ? ` · ${status}` : ''}`;
  });
  return `<!-- top-requests: written by .github/top-requests.mjs, edits here are overwritten -->
Ranked by 👍 plus duplicates. To vote, open the issue and add a 👍 there. The order isn't a promise or a schedule.

按 👍 加上重复的 issue 数排序。想投票请点进去按 👍，不用另开新的。排名不代表一定会做，也不代表先后。

${rows.join('\n')}

Open/Save dialogs in other apps: see #1288. / 其他程序的「打开／保存」对话框请看 #1288。

*Updated ${date}*
`;
}

/** Whether two texts of the pinned issue differ only in their "Updated" date (and line ends). */
export function sameList(a, b) {
  const plain = (text) => text.replace(/\r\n/g, '\n').replace(/^\*Updated .*\*$/m, '').trim();
  return plain(a) === plain(b);
}

const ISSUES = `query($owner: String!, $name: String!, $after: String) {
  repository(owner: $owner, name: $name) {
    issues(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number state stateReason
        labels(first: 20) { nodes { name } }
        reactions(content: THUMBS_UP) { totalCount }
        duplicateOf { number }
      }
    }
  }
}`;

async function load(repo) {
  const [owner, name] = repo.split('/');
  const issues = [];
  let after = null;
  do {
    const { data } = await github('POST', '/graphql', { query: ISSUES, variables: { owner, name, after } });
    if (data.errors) throw new Error(`GitHub answered ${JSON.stringify(data.errors)}`);
    const page = data.data.repository.issues;
    for (const node of page.nodes) {
      const duplicate = node.state === 'CLOSED' && node.stateReason === 'DUPLICATE';
      let duplicateOf = null;
      if (duplicate) {
        duplicateOf =
          node.duplicateOf?.number ??
          namedIn(await all(`/repos/${repo}/issues/${node.number}/comments?per_page=100`));
        if (!duplicateOf) console.log(`#${node.number} is closed as a duplicate, but nothing says of what`);
      }
      issues.push({
        number: node.number,
        open: node.state === 'OPEN',
        labels: node.labels.nodes.map((label) => label.name),
        thumbs: node.reactions.totalCount,
        duplicateOf,
      });
    }
    after = page.pageInfo.hasNextPage ? page.pageInfo.endCursor : null;
  } while (after);
  return issues;
}

async function main() {
  const repo = process.env.GITHUB_REPOSITORY;
  const ranked = rank(await load(repo));
  // An empty list means something went wrong reading, not that nobody wants anything.
  if (ranked.length === 0) throw new Error('no request has enough votes; leaving the issue as it is');
  const body = render(ranked, new Date().toISOString().slice(0, 10));
  console.log(body);
  if (process.env.DRY_RUN === 'true') return;
  const { data: now } = await github('GET', `/repos/${repo}/issues/${PINNED}`);
  if (sameList(now.body ?? '', body)) {
    console.log('the list is the same as on the issue; nothing written');
    return;
  }
  await github('PATCH', `/repos/${repo}/issues/${PINNED}`, { body });
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
