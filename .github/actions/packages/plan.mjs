// nightly-packages.yml's plan job: which platforms the published nightly
// already has at the checked-out commit, and if any has not, the version
// every package leg stamps. The record of each platform's commit, which the
// publish job reads and rewrites too. Conventions: docs/skills/ci-logic.md.

import { everyPage, github } from '../lib/github.mjs';
import { io } from '../lib/helpers.mjs';
import { MANIFEST, PLATFORMS, platformOf } from './assets.mjs';

/**
 * The workspace's version: the first line of `cargoToml` that reads
 * `version = "<version>"` from its first column, which in the root
 * Cargo.toml is `[workspace.package]`'s, the version the packaging tools
 * stamp (tools/rusty-photon-ci's packaging::workspace_version). None throws.
 */
export function workspaceVersion(cargoToml) {
  for (const line of cargoToml.split(/\r?\n/)) {
    const version = line.match(/^version = "(.*)"$/)?.[1];
    if (version !== undefined) return version;
  }
  throw new Error('could not read the workspace version from Cargo.toml');
}

/**
 * The nightly's version, `<base>+nightly.<stamp>.g<short>`, and the stamp's
 * UTC date (YYYYMMDD). The stamp is `now` in UTC to the minute, merged into
 * one numeric segment: the g<short> suffix carries no order (hex compares
 * lexically), so the stamp alone must sort a second same-day publish above
 * the first. Minute ties between published stamps cannot happen: the
 * workflow's concurrency group runs one at a time, and a publish lands only
 * after its run's build legs, which take minutes, so the next run mints its
 * stamp well after the previous publish. A failed run's stamp publishes
 * nothing and orders against nothing. The Debian packages, the MSI's file
 * name and the macOS tarballs carry this string; the rpm's `^` form and the
 * MSI's ProductVersion are derived from it.
 */
export function nightlyVersion({ base, now, short }) {
  const stamp = now.toISOString().replace(/\D/g, '').slice(0, 12);
  return { date: stamp.slice(0, 8), version: `${base}+nightly.${stamp}.g${short}` };
}

/**
 * The commit the repository's `nightly` tag names, or undefined when there is
 * no such tag. Publishing pushes the tag lightweight, so it names the commit;
 * an annotated tag, made by hand, is peeled to the commit it tags.
 */
export async function publishedNightly({ api, repo, token, ...options }) {
  const response = await github('Reading the nightly tag', `${api}/repos/${repo}/git/ref/tags/nightly`, { token, missing: true, ...options });
  if (response === undefined) return undefined;
  let { object } = await response.json();
  while (object.type === 'tag') {
    const tag = await github(`Reading the tag object ${object.sha}`, `${api}/repos/${repo}/git/tags/${object.sha}`, { token, ...options });
    ({ object } = await tag.json());
  }
  return object.sha;
}

/**
 * The record MANIFEST holds, `{ <platform>: { sha, version, date,
 * incomplete } }`, for the platforms it names: the commit a platform's
 * assets were built from, their nightly version and its UTC date
 * (YYYYMMDD), and `incomplete: true` while that platform's publish has not
 * finished: the publish job marks a platform so before it touches its
 * assets, and clears the mark only once its whole channel is through (the
 * tap for macos, the package repositories for linux). An incomplete
 * platform is built again, and the merged sums leave its assets out. A
 * platform the record does not name has never been published. Anything else
 * in it throws, since only the publish job writes it.
 */
export function parseManifest(text) {
  let record;
  try {
    record = JSON.parse(text);
  } catch (err) {
    throw new Error(`${MANIFEST} is not JSON (${err.message})`);
  }
  if (record === null || typeof record !== 'object' || Array.isArray(record)) throw new Error(`${MANIFEST} holds no object`);
  const unknown = Object.keys(record).filter((key) => !PLATFORMS.includes(key));
  if (unknown.length > 0) throw new Error(`${MANIFEST} names ${unknown.join(', ')}, no platform the nightly publishes`);
  const platforms = {};
  for (const platform of PLATFORMS.filter((p) => record[p] !== undefined)) {
    const { sha, version, date, incomplete = false } = record[platform] ?? {};
    const valid =
      typeof sha === 'string' &&
      /^[0-9a-f]{40}$/.test(sha) &&
      typeof version === 'string' &&
      version !== '' &&
      typeof date === 'string' &&
      /^\d{8}$/.test(date) &&
      typeof incomplete === 'boolean';
    if (!valid) throw new Error(`${MANIFEST}'s ${platform} is not a commit, a version and a date: ${JSON.stringify(record[platform])}`);
    platforms[platform] = { sha, version, date, ...(incomplete && { incomplete }) };
  }
  return platforms;
}

/** `platforms`, the record parseManifest reads, as MANIFEST's text: the platforms in PLATFORMS' order. */
export function manifestText(platforms) {
  const record = Object.fromEntries(PLATFORMS.filter((p) => platforms[p] !== undefined).map((p) => [p, platforms[p]]));
  return `${JSON.stringify(record, null, 2)}\n`;
}

// A nightly version in an asset's name: its date and its commit's short SHA.
// The rpms' names render the `+nightly.` differently, so a platform's debs,
// MSI or tarballs carry it.
const NIGHTLY = /\d+\.\d+\.\d+\+nightly\.(\d{8})\d{4}\.g([0-9a-f]{7,40})/;

/**
 * The record of a release that has no MANIFEST, whose assets all came from
 * one publish of every platform at the commit the nightly tag names, `sha`:
 * each platform with a package whose version names that commit, at `sha`,
 * with that version and its date. A platform with no such package is left
 * out, so it is built.
 */
export function recordFromTag(sha, assets) {
  const platforms = {};
  for (const platform of PLATFORMS) {
    for (const { name } of assets.filter((asset) => platformOf(asset.name) === platform)) {
      const found = name.match(NIGHTLY);
      if (found !== null && sha.startsWith(found[2])) {
        platforms[platform] = { sha, version: found[0], date: found[1] };
        break;
      }
    }
  }
  return platforms;
}

/**
 * The nightly release as it stands: the release (undefined when there is
 * none), every page of its assets as GitHub lists them, and the record of
 * each platform's commit. The record is MANIFEST's, downloaded through the
 * API; a release without one has it from the nightly tag (recordFromTag),
 * and no tag means no platform is published.
 */
export async function readNightly({ api, repo, token, ...options }) {
  const releases = `${api}/repos/${repo}/releases`;
  const found = await github('Reading the nightly release', `${releases}/tags/nightly`, { token, missing: true, ...options });
  const release = found === undefined ? undefined : await found.json();
  const assets =
    release === undefined
      ? []
      : await everyPage("Listing the nightly release's assets", `${releases}/${release.id}/assets?per_page=100`, { token, ...options });
  const manifest = assets.find(({ name }) => name === MANIFEST);
  if (manifest !== undefined) {
    const response = await github(`Downloading the nightly release's ${MANIFEST}`, `${releases}/assets/${manifest.id}`, {
      token,
      accept: 'application/octet-stream',
      ...options,
    });
    return { release, assets, platforms: parseManifest(await response.text()) };
  }
  const tag = await publishedNightly({ api, repo, token, ...options });
  return { release, assets, platforms: tag === undefined ? {} : recordFromTag(tag, assets) };
}

/**
 * The plan job's outputs for the checked-out commit `head`: for each
 * platform, `build_<platform>` ('true' when the release's record does not
 * have it at `head`, or has it there incomplete), `skip` ('true' when no platform builds, and nothing
 * else is computed), its `sha`, and the nightly's `date` and
 * `nightly_version`, from the workspace version in `cargoToml` and the time
 * `now`.
 */
export async function plan({ api, repo, token, head, cargoToml, now = new Date(), ...options }) {
  const { platforms } = await readNightly({ api, repo, token, ...options });
  const flags = {};
  for (const platform of PLATFORMS) {
    const published = platforms[platform];
    const build = published?.sha !== head || published.incomplete === true;
    flags[`build_${platform}`] = String(build);
    const state = published === undefined ? 'not published' : `published at ${published.sha}${published.incomplete ? ', not finished' : ''}`;
    io.stdout(`${platform}: ${state}; ${build ? `building ${head}` : 'up to date'}.\n`);
  }
  if (PLATFORMS.every((platform) => flags[`build_${platform}`] === 'false')) {
    io.stdout(`Every platform is published at ${head}; nothing to do.\n`);
    return { skip: 'true', sha: head, ...flags };
  }
  const { date, version } = nightlyVersion({ base: workspaceVersion(cargoToml), now, short: head.slice(0, 7) });
  io.stdout(`Nightly version: ${version}\n`);
  return { skip: 'false', sha: head, date, nightly_version: version, ...flags };
}
