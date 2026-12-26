// nightly-packages.yml's publish job: the platforms that passed given their
// new assets in the one rolling prerelease while the others keep theirs, the
// sums, the record of each platform's commit and the notes rewritten, and the
// nightly tag moved to the packaged commit, through the GitHub API.
// Conventions: docs/skills/ci-logic.md.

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
 * platform it lacks is not published), and a table of `assets` (`{ name,
 * sha256 }`). The docs link to the packaged commit `sha`. The rpm's version
 * is stated here because its asset's name cannot carry its `^`.
 */
export function releaseBody({ server = 'https://github.com', repo, sha, platforms, assets }) {
  const docs = `${server}/${repo}/blob/${sha}/docs`;
  const row = (platform) => {
    const record = platforms[platform];
    if (record === undefined) return `| ${LABELS[platform]} | not published | | |`;
    const rpm = platform === 'linux' ? ` (rpm: \`${record.version.replace('+nightly.', '^')}\`)` : '';
    return `| ${LABELS[platform]} | ${record.sha} | ${record.date} | \`${record.version}\`${rpm} |`;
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

// A kept platform's packages in `assets`, with the SHA-256 GitHub gives for
// each, in the sums' order. One without it throws, as the merged sums could
// not list it.
function keptSums(platform, assets) {
  const kept = assets
    .filter(({ name }) => platformOf(name) === platform)
    .map(({ name, digest }) => {
      const sum = typeof digest === 'string' ? digest.match(DIGEST)?.[1] : undefined;
      if (sum === undefined) {
        throw new Error(`The nightly release's ${name} has no SHA-256 from GitHub to list in the sums (its digest is ${JSON.stringify(digest ?? null)})`);
      }
      return { name, sha256: sum };
    });
  return inSumsOrder(kept);
}

/**
 * What publishing the platforms `publishing` changes in a
 * release that holds `assets` (as GitHub lists them) and whose record is
 * `published`: the nightly `version` of commit `sha`, built on `date`, whose
 * packages and sums files are in `dir`, and `fresh`, each publishing
 * platform's assets as its sums file lists them.
 *
 * - `deletes`: every asset but a kept platform's packages and sums file and
 *   the manifest: the publishing platforms' packages and sums files, the
 *   merged sums, and anything that is no platform's.
 * - `uploads`: the publishing platforms' packages and sums files, a kept
 *   platform's sums file where the release has none, from GitHub's SHA-256 of
 *   its packages, and the merged sums: every platform's sums, platform by
 *   platform.
 * - `record`: the publishing platforms at `sha`, the others as `published`
 *   has them; `manifest`, its file, which replaces `oldManifest`.
 * - `sums`: the assets the merged sums list.
 */
export function changes({ assets, published, publishing, fresh, dir, sha, version, date }) {
  const kept = PLATFORMS.filter((platform) => !publishing.includes(platform));
  const stays = ({ name }) => kept.includes(platformOf(name)) || kept.some((platform) => name === platformSums(platform)) || name === MANIFEST;
  const uploads = [];
  const sums = [];
  const record = {};
  for (const platform of PLATFORMS) {
    if (publishing.includes(platform)) {
      uploads.push(...[...fresh[platform].map(({ name }) => name), platformSums(platform)].map((name) => ({ name, file: path.join(dir, name) })));
      sums.push(...fresh[platform]);
      record[platform] = { sha, version, date };
    } else {
      const own = keptSums(platform, assets);
      if (own.length > 0 && !assets.some(({ name }) => name === platformSums(platform))) {
        uploads.push({ name: platformSums(platform), body: sumsText(own) });
      }
      sums.push(...own);
      if (published[platform] !== undefined) record[platform] = published[platform];
    }
  }
  uploads.push({ name: SUMS, body: sumsText(sums) });
  return {
    deletes: assets.filter((asset) => !stays(asset)),
    uploads,
    record,
    manifest: { name: MANIFEST, body: manifestText(record) },
    oldManifest: assets.find(({ name }) => name === MANIFEST),
    sums,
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

/**
 * Applies `change` (changes()) to the nightly release `release`, or to a new
 * one, made on the tag at `sha`, when it is undefined, with `body` as its
 * notes: the assets that go are deleted first, then the new ones uploaded,
 * then the notes rewritten, then the manifest replaced, last, so a run that
 * fails on the way leaves the old record, which still has the publishing
 * platforms at their old commits, and the next run builds them again. A
 * publishing platform is briefly without its assets, which this channel
 * accepts; a kept platform's stay where they are. The rewrite of an existing
 * release is sent again after a 5xx, since it sets the same fields; making
 * one is sent once.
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
  await inTurn(change.deletes, UPLOADS, (asset) => deleteAsset(releases, asset, context));
  io.stdout(`Deleted ${change.deletes.length} asset(s) the publish replaces.\n`);
  await inTurn(change.uploads, UPLOADS, (asset) => uploadAsset(releases, release, asset, context));
  io.stdout(`Uploaded ${change.uploads.length} asset(s) to ${release.html_url}\n`);
  if (found !== undefined) {
    await github('Rewriting the nightly release', `${releases}/${release.id}`, { ...context, method: 'PATCH', json: fields, attempts: 3 });
  }
  if (change.oldManifest !== undefined) await deleteAsset(releases, change.oldManifest, context);
  await uploadAsset(releases, release, change.manifest, context);
  io.stdout(`Recorded ${Object.keys(change.record).join(', ')} in ${MANIFEST}.\n`);
}

// The stamp of a nightly version, `<base>+nightly.<stamp>.g<short>`, which
// orders the nightlies by the minute their run planned them; '' for a version
// that has none, which orders before every stamp.
function stampOf(version) {
  return version.match(/\+nightly\.(\d{12})\./)?.[1] ?? '';
}

/**
 * Of `platforms`, the platforms that passed, the ones to publish as the
 * nightly `version`: those `published`, the record, lacks or has at an
 * older nightly. One it has at this run's nightly or a newer one stays, so
 * a re-run of a run's failed leg neither publishes the run's other
 * platforms a second time nor, once a later run has published, puts an
 * older build back.
 */
export function behind({ platforms, published, version }) {
  const stamp = stampOf(version);
  if (stamp === '') throw new Error(`the nightly version, ${JSON.stringify(version)}, has no +nightly.<stamp>`);
  return platforms.filter((platform) => published[platform] === undefined || stampOf(published[platform].version) < stamp);
}

/**
 * Publishes the platforms of `platforms`, the platforms that passed, that
 * the release has at an older nightly or not at all (behind), as the
 * nightly `version` of commit `sha`, built on `date`, from `dir`, where each
 * one's packages and sums file are (../nightly-assets): the release given
 * their assets in place of their old ones, the other platforms' kept, then
 * the nightly tag moved to `sha` unless the record holds a newer nightly.
 * Resolves to the platforms it published, none when the release has each
 * at this nightly or a newer one.
 */
export async function publishNightly({ api, repo, token, sha, date, version, dir, platforms, ...options }) {
  if (!/^[0-9a-f]{40}$/.test(sha)) throw new Error(`the packaged commit, ${JSON.stringify(sha)}, is not a SHA-1 in lowercase hex`);
  if (platforms.length === 0) throw new Error('no platform to publish');
  const { release, assets, platforms: published } = await readNightly({ api, repo, token, ...options });
  const publishing = behind({ platforms, published, version });
  for (const platform of platforms.filter((p) => !publishing.includes(p))) {
    io.stdout(`Not publishing ${platform}: the release has it at ${published[platform].version}, no older than ${version}.\n`);
  }
  if (publishing.length === 0) return [];
  const fresh = {};
  for (const platform of publishing) fresh[platform] = await readSums(dir, platformSums(platform));
  const kept = PLATFORMS.filter((platform) => !publishing.includes(platform));
  const keeping = kept.map((platform) => `${platform} (${published[platform] === undefined ? 'not published' : `at ${published[platform].sha}`})`);
  io.stdout(`Publishing ${publishing.join(', ')} at ${sha}${keeping.length > 0 ? `; keeping ${keeping.join(', ')}` : ''}.\n`);
  const change = changes({ assets, published, publishing, fresh, dir, sha, version, date });
  const body = releaseBody({ repo, sha, platforms: change.record, assets: change.sums });
  await publishRelease({ api, repo, token, release, sha, body, change, ...options });
  if (Object.values(change.record).every((record) => stampOf(record.version) <= stampOf(version))) {
    await moveTag({ api, repo, token, sha, ...options });
  } else {
    io.stdout('The nightly tag stays: the release holds a newer nightly than this one.\n');
  }
  return publishing;
}
