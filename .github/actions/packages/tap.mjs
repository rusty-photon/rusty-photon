// The Homebrew tap's formulas: a channel's formulas in the tap's Formula
// directory replaced by the ones `cargo ci brew-formulas` rendered, in one
// commit made through the GitHub API, or none when the tap already holds
// them. The token reaches this step alone, and no clone of the tap is kept
// to push from. Conventions: docs/skills/ci-logic.md.

import { readFile, readdir } from 'node:fs/promises';
import path from 'node:path';

import { github } from '../lib/github.mjs';
import { io } from '../lib/helpers.mjs';

/** The tap, its branch, and the directory its formulas are in. */
export const TAP = 'rusty-photon/homebrew-rusty-photon';
export const BRANCH = 'main';
export const FORMULA = 'Formula';

// The commit's author and committer, whoever owns the token: the API makes
// the token's owner both when a commit names neither.
const BOT = { name: 'github-actions[bot]', email: 'github-actions[bot]@users.noreply.github.com' };

// Each channel's commit message, for a version.
const MESSAGES = {
  nightly: (version) => `nightly: ${version}`,
  stable: (version) => `release: ${version}`,
};

// The writes a repeat leaves as they were, which fetchWithRetry may send again
// after a 5xx or no answer: a tree is named by its content, and a second
// commit is one more commit nothing points at. The branch moves once: a
// repeat after GitHub had moved it is no fast-forward from where it was.
const REPEATABLE = { attempts: 3 };

/**
 * Whether the file `name` in the tap's Formula directory is `channel`'s: the
 * nightly channel's formulas end in -nightly.rb, and the stable channel's are
 * the other .rb files. Anything else is neither's.
 */
export function belongsTo(channel, name) {
  if (!name.endsWith('.rb')) return false;
  return name.endsWith('-nightly.rb') === (channel === 'nightly');
}

/** The formulas in `dir`, as `{ name, content }`, by name. */
export async function readFormulas(dir) {
  const names = (await readdir(dir, { withFileTypes: true }))
    .filter((entry) => entry.isFile() && entry.name.endsWith('.rb'))
    .map(({ name }) => name)
    .sort();
  return Promise.all(names.map(async (name) => ({ name, content: await readFile(path.join(dir, name), 'utf8') })));
}

// The JSON answer to a request of the GitHub API (github).
async function answer(what, url, options) {
  return (await github(what, url, options)).json();
}

// The tip of the tap's branch: its commit `head`, that commit's `tree`, and
// the entries `present` in its Formula directory.
async function tip(repos, tap, branch, context) {
  const { object } = await answer(`Reading ${tap}'s ${branch}`, `${repos}/git/ref/heads/${branch}`, context);
  const head = object.sha;
  const { tree } = await answer(`Reading ${tap}'s commit ${head}`, `${repos}/git/commits/${head}`, context);
  const root = await answer(`Reading the tree of ${head}`, `${repos}/git/trees/${tree.sha}`, context);
  const dir = root.tree.find(({ path: name, type }) => name === FORMULA && type === 'tree');
  const present = dir ? (await answer(`Reading ${FORMULA} at ${head}`, `${repos}/git/trees/${dir.sha}`, context)).tree : [];
  return { head, tree, present };
}

// Commits the tree `made`, which holds `what`, on `head` with `message`,
// and moves the tap's branch to it as a fast-forward. Resolves to the commit.
async function commitTree(repos, tap, branch, context, { head, made, what, message }) {
  const commit = await answer(`Committing ${what}`,`${repos}/git/commits`, {
    ...context,
    json: { message, tree: made, parents: [head], author: BOT, committer: BOT },
    ...REPEATABLE,
  });
  await github(`Moving ${tap}'s ${branch} to ${commit.sha}`, `${repos}/git/refs/heads/${branch}`, {
    ...context,
    method: 'PATCH',
    json: { sha: commit.sha, force: false },
  });
  return commit;
}

/**
 * Commits `formulas` (`{ name, content }`) to the tap's Formula directory in
 * place of every formula `channel` ('nightly' or 'stable') had there, so a
 * service dropped from the set does not linger; the other channel's formulas
 * stay as they are. The commit goes on the tip of the tap's branch, which
 * moves to it only as a fast-forward, so a branch that moved meanwhile fails
 * rather than lose what it gained. When the tap already holds exactly these
 * formulas, nothing is committed. Resolves to `{ outcome }`, 'current' or
 * 'committed', with the commit's `sha`.
 *
 * With `check`, it stops once it has written the tree, which takes the same
 * right to write the tap as the commit: a run can thus find a token that
 * can no longer write the tap before it publishes anything the formulas
 * point at. The tree is named by its content, and nothing points at it.
 * Resolves to `{ outcome: 'checked' }`.
 */
export async function commitFormulas({ api, token, channel, version, formulas, check = false, tap = TAP, branch = BRANCH, ...options }) {
  if (!Object.hasOwn(MESSAGES, channel)) throw new Error(`no channel ${JSON.stringify(channel)}; it is nightly or stable`);
  if (formulas.length === 0) throw new Error(`no ${channel} formula to commit`);
  const strays = formulas.filter(({ name }) => !belongsTo(channel, name)).map(({ name }) => name);
  if (strays.length > 0) throw new Error(`${strays.join(', ')} would not be the ${channel} channel's in the tap`);

  const repos = `${api}/repos/${tap}`;
  const context = { token, ...options };
  const { head, tree, present } = await tip(repos, tap, branch, context);

  const rendered = new Set(formulas.map(({ name }) => name));
  const gone = present.filter(({ path: name }) => belongsTo(channel, name) && !rendered.has(name));
  const entries = [
    ...gone.map(({ path: name, mode }) => ({ path: `${FORMULA}/${name}`, mode, type: 'blob', sha: null })),
    ...formulas.map(({ name, content }) => ({ path: `${FORMULA}/${name}`, mode: '100644', type: 'blob', content })),
  ];
  // A tree is named by its content, so one equal to the commit's own holds
  // the formulas already.
  const made = await answer(`Writing the tree with the ${channel} formulas`, `${repos}/git/trees`, {
    ...context,
    json: { base_tree: tree.sha, tree: entries },
    ...REPEATABLE,
  });
  if (check) {
    io.stdout(`The token can write ${tap}: it wrote the tree of the ${channel} formulas, ${made.sha}. Nothing is committed yet.\n`);
    return { outcome: 'checked' };
  }
  if (made.sha === tree.sha) {
    io.stdout(`${tap} already holds these ${channel} formulas; nothing to commit.\n`);
    return { outcome: 'current' };
  }
  const commit = await commitTree(repos, tap, branch, context, { head, made: made.sha, what: `the ${channel} formulas`, message: MESSAGES[channel](version) });
  io.stdout(`Committed ${formulas.length} ${channel} formula(s) to ${tap} as ${commit.sha}, deleting ${gone.length}.\n`);
  return { outcome: 'committed', sha: commit.sha };
}

/** The nightly channel's meta-formula, which depends on every -nightly formula. */
export const NIGHTLY_META = 'rusty-photon-nightly.rb';

/** The merged checksum manifest, which a meta-formula pinned to it downloads; one is pointed at the macOS sums instead. */
export const MERGED_SUMS = 'SHA256SUMS.txt';

// How many times `pattern` (a string, or a regular expression) is in `text`.
function count(text, pattern) {
  if (typeof pattern === 'string') return text.split(pattern).length - 1;
  return [...text.matchAll(new RegExp(pattern.source, `${pattern.flags}g`))].length;
}

/**
 * The nightly meta-formula `text` made to download the release's `sums`
 * pinned to `sha256` where it downloads MERGED_SUMS, as `cargo ci
 * brew-formulas --sums` renders it: its url, sha256, install and test lines,
 * and nothing else. Undefined when it downloads `sums` already. A formula
 * of another shape throws rather than be guessed at.
 */
export function pointMetaAtSums(text, { sums, sha256 }) {
  if (!/^[0-9a-f]{64}$/.test(sha256)) throw new Error(`${JSON.stringify(sha256)} is not a SHA-256 in lowercase hex`);
  const url = text.match(/^ {2}url "(.+)\/([^/"]+)"$/m);
  if (url === null) throw new Error(`${NIGHTLY_META} has no url line`);
  if (url[2] === sums) return undefined;
  if (url[2] !== MERGED_SUMS) throw new Error(`${NIGHTLY_META} downloads ${url[2]}, which is neither ${MERGED_SUMS} nor ${sums}`);
  const lines = [
    [`  url "${url[1]}/${MERGED_SUMS}"`, `  url "${url[1]}/${sums}"`],
    [/^ {2}sha256 "[0-9a-f]{64}"$/m, `  sha256 "${sha256}"`],
    [`    prefix.install "${MERGED_SUMS}"`, `    prefix.install "${sums}"`],
    [`    assert_path_exists prefix/"${MERGED_SUMS}"`, `    assert_path_exists prefix/"${sums}"`],
  ];
  let pointed = text;
  for (const [from, to] of lines) {
    if (count(pointed, from) !== 1) throw new Error(`${NIGHTLY_META} has no single line ${String(from)} to rewrite`);
    pointed = pointed.replace(from, to);
  }
  return pointed;
}

/**
 * Points the tap's nightly meta-formula at the release's `sums`, pinned to
 * `sha256`, where it still downloads MERGED_SUMS (pointMetaAtSums), in one
 * commit on the tap's branch, moved to as a fast-forward; the per-service
 * formulas stay as they are. For a night the nightly publishes without
 * macos, whose formulas a macOS publish renders: the merged sums change
 * with every publish, which would break the pin. Resolves to `{ outcome }`:
 * 'absent' when the tap has no such formula, 'current' when it downloads
 * `sums` already, or 'committed', with the commit's `sha`.
 */
export async function pointNightlyMeta({ api, token, sums, sha256, tap = TAP, branch = BRANCH, ...options }) {
  const repos = `${api}/repos/${tap}`;
  const context = { token, ...options };
  const { head, tree, present } = await tip(repos, tap, branch, context);
  const entry = present.find(({ path: name, type }) => name === NIGHTLY_META && type === 'blob');
  if (entry === undefined) {
    io.stdout(`${tap} has no ${FORMULA}/${NIGHTLY_META}; nothing to point.\n`);
    return { outcome: 'absent' };
  }
  const blob = await answer(`Reading ${FORMULA}/${NIGHTLY_META} at ${head}`, `${repos}/git/blobs/${entry.sha}`, context);
  const content = pointMetaAtSums(Buffer.from(blob.content, blob.encoding).toString('utf8'), { sums, sha256 });
  if (content === undefined) {
    io.stdout(`${tap}'s ${NIGHTLY_META} downloads ${sums} already; nothing to commit.\n`);
    return { outcome: 'current' };
  }
  const made = await answer(`Writing the tree with ${NIGHTLY_META}`, `${repos}/git/trees`, {
    ...context,
    json: { base_tree: tree.sha, tree: [{ path: `${FORMULA}/${NIGHTLY_META}`, mode: entry.mode, type: 'blob', content }] },
    ...REPEATABLE,
  });
  const commit = await commitTree(repos, tap, branch, context, { head, made: made.sha, what: NIGHTLY_META, message: `nightly: ${NIGHTLY_META} downloads ${sums}` });
  io.stdout(`Pointed ${tap}'s ${NIGHTLY_META} at ${sums} (${sha256}) as ${commit.sha}.\n`);
  return { outcome: 'committed', sha: commit.sha };
}
