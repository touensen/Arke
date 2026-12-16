// Closes issues that are only waiting for an answer that hasn't come. Run once a day by
// .github/workflows/close-stale.yml.
//
// - "needs testing": the fix is out in a stable release (the release notice says so) and, for a
//   week since then and since the maintainer last wrote, nobody else has said anything. Closed as
//   completed.
// - "needs info": the maintainer asked something, and for two weeks nobody else has written.
//   Closed as not planned. Issues also labeled "planned" stay open: they are kept for the feature,
//   not for the answer.
//
// Any comment from someone other than the maintainers or a bot after that point keeps the issue
// open, so a "still happens" is always seen. Each close leaves a comment saying why and how to get
// the issue reopened.

import { pathToFileURL } from 'node:url';

const DAY = 24 * 60 * 60 * 1000;
export const TESTED_AFTER = 7 * DAY;
export const INFO_AFTER = 14 * DAY;
const STABLE_NOTICE = '<!-- release-notice:stable -->';
const MAINTAINERS = ['OWNER', 'MEMBER', 'COLLABORATOR'];

export const CLOSED_TESTED = `Closing this: the fix has been out for a week and nobody has said it still happens. If it does, say so here and it will be reopened.

修正已经发布一周，没有收到问题还在的反馈，先关闭。如果问题还在，请在这里留言，会重新打开。`;

export const CLOSED_NO_INFO = `Closing this for now: there's been no answer to the question above for two weeks. If you can add it, comment here and it will be reopened.

两周内没有收到上面问题的回复，先关闭。补充之后请在这里留言，会重新打开。`;

const isBot = (comment) => comment.user?.type === 'Bot';
const isMaintainer = (comment) => MAINTAINERS.includes(comment.author_association);
const at = (comment) => Date.parse(comment.created_at);

/** What to do with one open issue, given its comments oldest first: `null` to leave it, or how to
 * close it and what to say. */
export function verdict(issue, comments, now = Date.now()) {
  if (issue.locked || issue.pull_request) return null;
  const labels = new Set(issue.labels.map((label) => (typeof label === 'string' ? label : label.name)));
  let start;
  let wait;
  let close;
  if (labels.has('needs testing')) {
    const notice = comments.findLastIndex((c) => isBot(c) && c.body?.includes(STABLE_NOTICE));
    if (notice < 0) return null;
    start = notice;
    wait = TESTED_AFTER;
    close = { reason: 'completed', body: CLOSED_TESTED };
  } else if (labels.has('needs info') && !labels.has('planned')) {
    const asked = comments.findLastIndex(isMaintainer);
    if (asked < 0) return null;
    start = asked;
    wait = INFO_AFTER;
    close = { reason: 'not_planned', body: CLOSED_NO_INFO };
  } else {
    return null;
  }
  const after = comments.slice(start + 1);
  if (after.some((c) => !isBot(c) && !isMaintainer(c))) return null;
  // A maintainer writing again (a question, a workaround) starts the wait over.
  const last = Math.max(at(comments[start]), ...after.filter(isMaintainer).map(at));
  return now - last >= wait ? close : null;
}

export async function github(method, path, body) {
  const response = await fetch(`https://api.github.com${path}`, {
    method,
    headers: {
      authorization: `bearer ${process.env.GH_TOKEN}`,
      accept: 'application/vnd.github+json',
      'content-type': 'application/json',
    },
    body: body && JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${method} ${path}: GitHub answered ${response.status} ${await response.text()}`);
  return { data: await response.json(), next: /<([^>]+)>;\s*rel="next"/.exec(response.headers.get('link') ?? '')?.[1] };
}

/** Every item of a list, through all its pages. */
export async function all(path) {
  const items = [];
  let url = path;
  while (url) {
    const { data, next } = await github('GET', url.replace('https://api.github.com', ''));
    items.push(...data);
    url = next;
  }
  return items;
}

async function main() {
  const repo = process.env.GITHUB_REPOSITORY;
  const dryRun = process.env.DRY_RUN === 'true';
  const seen = new Map();
  for (const label of ['needs testing', 'needs info']) {
    for (const issue of await all(`/repos/${repo}/issues?state=open&per_page=100&labels=${encodeURIComponent(label)}`)) {
      seen.set(issue.number, issue);
    }
  }
  for (const issue of [...seen.values()].sort((a, b) => a.number - b.number)) {
    const comments = await all(`/repos/${repo}/issues/${issue.number}/comments?per_page=100`);
    const close = verdict(issue, comments);
    if (!close) continue;
    console.log(`${dryRun ? 'would close' : 'closing'} #${issue.number} as ${close.reason}: ${issue.title}`);
    if (dryRun) continue;
    await github('POST', `/repos/${repo}/issues/${issue.number}/comments`, { body: close.body });
    await github('PATCH', `/repos/${repo}/issues/${issue.number}`, { state: 'closed', state_reason: close.reason });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
