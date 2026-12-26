// nightly-packages.yml's publish job: the platforms that passed given their
// new assets in the one rolling prerelease while the others keep theirs, the
// sums, the record of each platform's commit and the notes rewritten, and the
// nightly tag moved to the packaged commit, through the GitHub API.
// Conventions: docs/skills/ci-logic.md.

import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import path from 'node:path';

import { everyPage, github } from '../lib/github.mjs';
import { io, isTransient, retry } from '../lib/helpers.mjs';
import { MANIFEST, PLATFORMS, SUMS, inSumsOrder, mediaType, platformOf, platformSums, readSums, sumsText } from './assets.mjs';
import { manifestText, readNightly } from './plan.mjs';

/** The tag and the release, which publishing moves and rewrites. */
export const TAG = 'nightly';
export const TITLE = 'Nightly packages';

// Uploads under way at once, as gh release upload runs them.
const UPLOADS = 5;

// How long one upload may take, its body included: the MSI is over 100 MB.
const UPLOAD_TIMEOUT_MS = 600_000;

// What the notes call each platform's assets.
const LABELS = { linux: 'Linux: debs and rpms', windows: 'Windows: suite MSI', macos: 'macOS: arm64 tarballs' };

// The SHA-256 in an asset's digest, which GitHub gives for an asset uploaded
// since mid-2025.
const DIGEST = /^sha256:([0-9a-f]{64})$/;

/**
 * The release's notes: a row per platform with the commit its assets were
 * built from, their date and nightly version (`platforms`, the record; a
 * platform it lacks is not published, and one it has incomplete is said to
 * be unfinished), and a table of `assets` (`{ name, sha256 }`). The docs
 * link to the packaged commit `sha`. The rpm's version is stated here
 * because its asset's name cannot carry its `^`.
 */
export function releaseBody({ server = 'https://github.com', repo, sha, platforms, assets }) {
  const docs = `${server}/${repo}/blob/${sha}/docs`;
  const row = (platform) => {
    const record = platforms[platform];
    if (record === undefined) return `| ${LABELS[platform]} | not published | | |`;
    const rpm = platform === 'linux' ? ` (rpm: \`${record.version.replace('+nightly.', '^')}\`)` : '';
    const unfinished = record.incomplete ? ' (unfinished: the next run publishes it again, and the sums leave its assets out)' : '';
    return `| ${LABELS[platform]} | ${record.sha}${unfinished} | ${record.date} | \`${record.version}\`${rpm} |`;
  };
  return [
    'Rolling nightly build of `main`, published platform by platform: a',
    "platform's assets are replaced when its build passes, and the others",
    'keep theirs, so each can be at another commit. No dated history; fetch',
    '`SHA256SUMS.txt` from this release for the current filenames',
    "(`SHA256SUMS-<platform>.txt` lists one platform's). Install and",
    `channel semantics: [docs/packaging.md](${docs}/packaging.md#nightly-channel)`,
    `(Windows: [docs/packaging-windows.md](${docs}/packaging-windows.md#nightly-channel),`,
    `macOS: [docs/packaging-macos.md](${docs}/packaging-macos.md#nightly-channel)).`,
    '',
    '| Platform | Source | Built (UTC) | Nightly version |',
    '|----------|--------|-------------|-----------------|',
    ...PLATFORMS.map(row),
    '',
    "- **Nightly version**: the Debian version, the MSI filename, and the macOS tarball/formula version; the MSI's Programs & Features version renders as `<base>.<YYDDD>`",
    "- **RPM version**: the Linux row's `rpm:` one, which `rpm -q` shows; the asset filenames render its `^` as `.` because GitHub rewrites it at upload",
    "- **macOS**: don't download the tarballs by hand — `brew tap rusty-photon/rusty-photon && brew install rusty-photon-nightly` (the formulas point here)",
    '',
    '| Asset | SHA-256 |',
    '|-------|---------|',
    ...assets.map(({ name, sha256 }) => `| \`${name}\` | \`${sha256}\` |`),
    '',
  ].join('\n');
}

// The SHA-256 GitHub gives for `asset`, or undefined.
function digestOf({ digest }) {
  return typeof digest === 'string' ? digest.match(DIGEST)?.[1] : undefined;
}

// A kept platform's packages in `assets`, with the SHA-256 GitHub gives for
// each, in the sums' order; undefined when one has none, as an upload left
// half made does, since the sums cannot list it.
function keptSums(platform, assets) {
  const kept = assets.filter(({ name }) => platformOf(name) === platform).map((asset) => ({ name: asset.name, sha256: digestOf(asset) }));
  return kept.some(({ sha256 }) => sha256 === undefined) ? undefined : inSumsOrder(kept);
}

/**
 * What publishing the platforms `publishing` changes in a release that holds
 * `assets` (as GitHub lists them) and whose record is `published`: the
 * nightly `version` of commit `sha`, built on `date`, whose packages and sums
 * files are in `dir`, and `fresh`, each publishing platform's assets as its
 * sums file lists them.
 *
 * A kept platform is trusted when the record has it complete and GitHub
 * gives a SHA-256 for each of its packages. One that is not, left so by a
 * publish that failed part way, keeps its assets where they are but is in
 * no sums, and the record has it incomplete, so the next run builds it.
 *
 * - `deletes`: every asset but a kept platform's packages and sums file and
 *   the manifest: the publishing platforms' packages and sums files, the
 *   merged sums, and anything that is no platform's.
 * - `uploads`: the publishing platforms' packages and sums files, a trusted
 *   kept platform's sums file where the release has none, from GitHub's
 *   SHA-256 of its packages, and the merged sums: the publishing and the
 *   trusted kept platforms' sums, platform by platform.
 * - `record`: the publishing platforms at `sha`, incomplete until their whole
 *   channel is through (finishNightly), the others as `published` has them,
 *   an untrusted one incomplete; it replaces `oldManifest`.
 * - `sums`: the assets the merged sums list.
 * - `sumsSha256`: each trusted kept platform's sums file's SHA-256 as the
 *   release has it after the publish.
 */
export function changes({ assets, published, publishing, fresh, dir, sha, version, date }) {
  const kept = PLATFORMS.filter((platform) => !publishing.includes(platform));
  const stays = ({ name }) => kept.includes(platformOf(name)) || kept.some((platform) => name === platformSums(platform)) || name === MANIFEST;
  const uploads = [];
  const sums = [];
  const record = {};
  const sumsSha256 = {};
  for (const platform of PLATFORMS) {
    const was = published[platform];
    if (publishing.includes(platform)) {
      uploads.push(...[...fresh[platform].map(({ name }) => name), platformSums(platform)].map((name) => ({ name, file: path.join(dir, name) })));
      sums.push(...fresh[platform]);
      record[platform] = { sha, version, date, incomplete: true };
      continue;
    }
    const own = was?.incomplete ? undefined : keptSums(platform, assets);
    if (own === undefined) {
      if (was !== undefined) record[platform] = { ...was, incomplete: true };
      continue;
    }
    const file = assets.find(({ name }) => name === platformSums(platform));
    if (own.length > 0 && file === undefined) {
      const body = sumsText(own);
      uploads.push({ name: platformSums(platform), body });
      sumsSha256[platform] = createHash('sha256').update(body).digest('hex');
    } else if (file !== undefined && digestOf(file) !== undefined) {
      sumsSha256[platform] = digestOf(file);
    }
    sums.push(...own);
    if (was !== undefined) record[platform] = was;
  }
  uploads.push({ name: SUMS, body: sumsText(sums) });
  return {
    deletes: assets.filter((asset) => !stays(asset)),
    uploads,
    record,
    oldManifest: assets.find(({ name }) => name === MANIFEST),
    sums,
    sumsSha256,
  };
}

/**
 * Points the nightly tag at `sha`, wherever it was, as a lightweight tag: the
 * ref moved by force, or made when there is none. Moving it is sent again
 * after a 5xx, since setting it to the same commit twice changes nothing;
 * making it is sent once, as a repeat GitHub had acted on would fail.
 */
export async function moveTag({ api, repo, token, sha, ...options }) {
  const refs = `${api}/repos/${repo}/git`;
  const current = await github('Reading the nightly tag', `${refs}/ref/tags/${TAG}`, { token, missing: true, ...options });
  if (current === undefined) {
    await github(`Making the nightly tag at ${sha}`, `${refs}/refs`, { token, json: { ref: `refs/tags/${TAG}`, sha }, ...options });
  } else {
    await github(`Moving the nightly tag to ${sha}`, `${refs}/refs/tags/${TAG}`, {
      token,
      method: 'PATCH',
      json: { sha, force: true },
      attempts: 3,
      ...options,
    });
  }
  io.stdout(`The nightly tag is at ${sha}.\n`);
}

// Runs `fn` on each of `items`, `size` at a time. The first failure rejects,
// once the calls under way have ended, and no further call starts.
async function inTurn(items, size, fn) {
  const queue = [...items];
  const failures = [];
  const worker = async () => {
    while (queue.length > 0 && failures.length === 0) {
      const item = queue.shift();
      try {
        await fn(item);
      } catch (err) {
        failures.push(err);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(size, items.length) }, worker));
  if (failures.length > 0) throw failures[0];
}

// Deletes `asset` from the release; one already gone is no error.
async function deleteAsset(releases, asset, context) {
  await github(`Deleting ${asset.name}`, `${releases}/assets/${asset.id}`, { ...context, method: 'DELETE', missing: true });
}

/**
 * Uploads `body`, or the bytes of `file`, to the release as `name`. An upload
 * that fails transiently is tried again, up to three times in all, and
 * before each retry an asset the failed attempt left under that name, half
 * made or whole, is deleted, since GitHub refuses a second asset of one name.
 * GitHub's name for the asset must be `name`: one it renamed would not match
 * the sums.
 */
async function uploadAsset(releases, release, { name, file, body: text }, context) {
  const uploads = release.upload_url.replace(/\{.*\}$/, '');
  const body = text === undefined ? await readFile(file) : Buffer.from(text);
  await retry(
    async (attempt) => {
      if (attempt > 1) {
        const listed = await everyPage("Listing the nightly release's assets", `${releases}/${release.id}/assets?per_page=100`, context);
        for (const left of listed.filter((asset) => asset.name === name)) await deleteAsset(releases, left, context);
      }
      const response = await github(`Uploading ${name}`, `${uploads}?${new URLSearchParams({ name })}`, {
        ...context,
        upload: { body, type: mediaType(name) },
        attempts: 1,
        timeoutMs: UPLOAD_TIMEOUT_MS,
      });
      const asset = await response.json();
      if (asset.name !== name) throw new Error(`GitHub named the upload of ${name} ${asset.name}, which the sums do not list`);
    },
    { attempts: 3, delayMs: context.delayMs, label: `upload ${name}`, isRetryable: (err) => isTransient(err.cause ?? err) },
  );
}

// Replaces the release's manifest, `old` (undefined: none), with the record
// `record`: the old one deleted, then the new one uploaded.
async function replaceManifest(releases, release, old, record, context) {
  if (old !== undefined) await deleteAsset(releases, old, context);
  await uploadAsset(releases, release, { name: MANIFEST, body: manifestText(record) }, context);
}

// `record`'s platforms as text for the log, each with its mark.
function recorded(record) {
  return Object.entries(record)
    .map(([platform, { incomplete }]) => `${platform}${incomplete ? ' (incomplete)' : ''}`)
    .join(', ');
}

/**
 * Applies `change` (changes()) to the nightly release `release`, or to a new
 * one, made on the tag at `sha`, when it is undefined, with `body` as its
 * notes: the record first, which has the publishing platforms incomplete,
 * then the assets that go deleted, then the new ones uploaded, then the
 * notes rewritten. So a run that fails on the way leaves those platforms
 * incomplete: the next run builds them again, and a publish of another
 * platform before that leaves their assets out of the sums. A publishing
 * platform is briefly without its assets, which this channel accepts; a kept
 * platform's stay where they are. The rewrite of an existing release is sent
 * again after a 5xx, since it sets the same fields; making one is sent once.
 */
export async function publishRelease({ api, repo, token, release: found, sha, body, change, ...options }) {
  const releases = `${api}/repos/${repo}/releases`;
  const context = { token, ...options };
  const fields = { name: TITLE, body, prerelease: true };
  let release = found;
  if (release === undefined) {
    const made = await github('Making the nightly release', releases, { ...context, json: { tag_name: TAG, target_commitish: sha, ...fields } });
    release = await made.json();
    io.stdout('Made the nightly release.\n');
  }
  await replaceManifest(releases, release, change.oldManifest, change.record, context);
  io.stdout(`Recorded ${recorded(change.record)} in ${MANIFEST}.\n`);
  await inTurn(change.deletes, UPLOADS, (asset) => deleteAsset(releases, asset, context));
  io.stdout(`Deleted ${change.deletes.length} asset(s) the publish replaces.\n`);
  await inTurn(change.uploads, UPLOADS, (asset) => uploadAsset(releases, release, asset, context));
  io.stdout(`Uploaded ${change.uploads.length} asset(s) to ${release.html_url}\n`);
  if (found !== undefined) {
    await github('Rewriting the nightly release', `${releases}/${release.id}`, { ...context, method: 'PATCH', json: fields, attempts: 3 });
  }
}

// The stamp of a nightly version, `<base>+nightly.<stamp>.g<short>`, which
// orders the nightlies by the minute their run planned them; '' for a version
// that has none, which orders before every stamp.
function stampOf(version) {
  return version.match(/\+nightly\.(\d{12})\./)?.[1] ?? '';
}

/**
 * Of `platforms`, the platforms that passed, the ones to publish as the
 * nightly `version`: those `published`, the record, lacks, has at an older
 * nightly, or has at this one incomplete. One it has complete at this run's
 * nightly, or at a newer one, stays, so a re-run of a run's failed leg
 * neither publishes the run's other platforms a second time nor, once a
 * later run has published, puts an older build back; a re-run does publish
 * again a platform whose publish this run did not finish.
 */
export function behind({ platforms, published, version }) {
  const stamp = stampOf(version);
  if (stamp === '') throw new Error(`the nightly version, ${JSON.stringify(version)}, has no +nightly.<stamp>`);
  return platforms.filter((platform) => {
    const was = published[platform];
    if (was === undefined) return true;
    const at = stampOf(was.version);
    return at < stamp || (at === stamp && was.incomplete === true);
  });
}

/**
 * Publishes the platforms of `platforms`, the platforms that passed, that
 * are behind (behind()), as the nightly `version` of commit `sha`, built on
 * `date`, from `dir`, where each one's packages and sums file are
 * (../nightly-assets): the release given their assets in place of their old
 * ones, the other platforms' kept, then the nightly tag moved to `sha`
 * unless the record holds a newer nightly. The record keeps the publishing
 * platforms incomplete until finishNightly, once their channel is through;
 * the notes show them as published, which their assets are. Resolves to
 * `published`, the platforms it published, none when the release has each
 * at this nightly or a newer one, and `sumsSha256` (changes()).
 */
export async function publishNightly({ api, repo, token, sha, date, version, dir, platforms, ...options }) {
  if (!/^[0-9a-f]{40}$/.test(sha)) throw new Error(`the packaged commit, ${JSON.stringify(sha)}, is not a SHA-1 in lowercase hex`);
  if (platforms.length === 0) throw new Error('no platform to publish');
  const { release, assets, platforms: published } = await readNightly({ api, repo, token, ...options });
  const publishing = behind({ platforms, published, version });
  for (const platform of platforms.filter((p) => !publishing.includes(p))) {
    io.stdout(`Not publishing ${platform}: the release has it at ${published[platform].version}, no older than ${version}.\n`);
  }
  if (publishing.length === 0) return { published: [], sumsSha256: {} };
  const fresh = {};
  for (const platform of publishing) fresh[platform] = await readSums(dir, platformSums(platform));
  const kept = PLATFORMS.filter((platform) => !publishing.includes(platform));
  const keeping = kept.map((platform) => `${platform} (${published[platform] === undefined ? 'not published' : `at ${published[platform].sha}`})`);
  io.stdout(`Publishing ${publishing.join(', ')} at ${sha}${keeping.length > 0 ? `; keeping ${keeping.join(', ')}` : ''}.\n`);
  const change = changes({ assets, published, publishing, fresh, dir, sha, version, date });
  const shown = Object.fromEntries(
    Object.entries(change.record).map(([platform, { incomplete, ...at }]) => [platform, publishing.includes(platform) ? at : { ...at, incomplete }]),
  );
  const body = releaseBody({ repo, sha, platforms: shown, assets: change.sums });
  await publishRelease({ api, repo, token, release, sha, body, change, ...options });
  if (Object.values(change.record).every((record) => stampOf(record.version) <= stampOf(version))) {
    await moveTag({ api, repo, token, sha, ...options });
  } else {
    io.stdout('The nightly tag stays: the release holds a newer nightly than this one.\n');
  }
  return { published: publishing, sumsSha256: change.sumsSha256 };
}

/**
 * Records `platforms` complete at the nightly `version`, once each one's
 * whole channel is through: its assets, which publishNightly left it
 * incomplete with, and the tap for macos or the package repositories for
 * linux. A platform the record has at another version is left as it is,
 * as is the record when nothing changes. Resolves to the platforms the
 * record has complete at `version` afterwards, of `platforms`.
 */
export async function finishNightly({ api, repo, token, version, platforms, ...options }) {
  if (platforms.length === 0) return [];
  const { release, assets, platforms: published } = await readNightly({ api, repo, token, ...options });
  const record = { ...published };
  const finished = [];
  for (const platform of platforms) {
    const was = published[platform];
    if (was?.version !== version) {
      io.stdout(`Not finishing ${platform}: the release has it at ${was?.version ?? 'no version'}, not ${version}.\n`);
      continue;
    }
    const { incomplete, ...at } = was;
    record[platform] = at;
    finished.push(platform);
  }
  if (finished.some((platform) => published[platform].incomplete)) {
    const context = { token, ...options };
    const old = assets.find(({ name }) => name === MANIFEST);
    await replaceManifest(`${api}/repos/${repo}/releases`, release, old, record, context);
    io.stdout(`Recorded ${recorded(record)} in ${MANIFEST}.\n`);
  }
  return finished;
}
