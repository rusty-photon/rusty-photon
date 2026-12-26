// nightly-packages.yml's publish job, before anything is published: the
// release assets' names, the platform each belongs to, and the SHA-256 of
// each, which the release, its notes and the -nightly formulas all read.
// Conventions: docs/skills/ci-logic.md.

import { createReadStream } from 'node:fs';
import { readFile, readdir, rename, writeFile } from 'node:fs/promises';
import path from 'node:path';

import { io, sha256 } from '../lib/helpers.mjs';

/**
 * The platforms the release carries, in the order its sums and notes list
 * them. Each publishes on its own, when its legs pass: linux the debs and
 * rpms (and the apt and dnf repositories, which are not release assets),
 * windows the suite MSI, macos the tarballs the -nightly formulas install.
 */
export const PLATFORMS = ['linux', 'windows', 'macos'];

/** The merged sums file: every platform's assets, which the manual download reads. */
export const SUMS = 'SHA256SUMS.txt';

/** The release's record of the commit, version and date each platform's assets were built from. */
export const MANIFEST = 'nightly-platforms.json';

/**
 * A platform's own sums file, which changes only when that platform
 * publishes: the nightly meta-formula downloads the macOS one, pinned to
 * its SHA-256.
 */
export function platformSums(platform) {
  return `SHA256SUMS-${platform}.txt`;
}

/**
 * The kinds of package the release carries, in the order the sums list them:
 * each with the end of its file names, the media type it is uploaded as
 * (gh's, which the release's assets carry), and its platform. The macOS
 * tarballs are named as `cargo ci build-tarballs` names them,
 * `rusty-photon-<svc>-<version>-aarch64-apple-darwin.tar.gz`.
 */
export const KINDS = [
  { extension: '.deb', type: 'application/x-debian-package', platform: 'linux' },
  { extension: '.rpm', type: 'application/x-rpm', platform: 'linux' },
  { extension: '.msi', type: 'application/x-msi', platform: 'windows' },
  { extension: '-apple-darwin.tar.gz', type: 'application/x-gtar', platform: 'macos' },
];

/** The media type the sums files are uploaded as. */
export const SUMS_TYPE = 'text/plain; charset=utf-8';

/** The media type the manifest is uploaded as. */
export const MANIFEST_TYPE = 'application/json';

// The kind `name` is, by its end, or undefined.
function kindOf(name) {
  return KINDS.findIndex(({ extension }) => name.endsWith(extension));
}

/**
 * The platform the package `name` belongs to, or undefined for anything
 * that is no package: the sums files, the manifest, a stray file.
 */
export function platformOf(name) {
  return KINDS[kindOf(name)]?.platform;
}

/** `assets` (`{ name, … }`, every one a package) in the sums' order: kind by kind, by name within one. */
export function inSumsOrder(assets) {
  const order = (asset) => kindOf(asset.name);
  return [...assets].sort((a, b) => order(a) - order(b) || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
}

/** `assets` (`{ name, sha256 }`) as a sums file, in sha256sum's format, which `sha256sum -c` checks. */
export function sumsText(assets) {
  return assets.map(({ name, sha256: sum }) => `${sum}  ${name}\n`).join('');
}

/**
 * The platforms a `platforms` input names, separated by spaces or commas, in
 * PLATFORMS' order. A name that is no platform throws, and so does none
 * unless `none` allows it.
 */
export function parsePlatforms(text, { none = false } = {}) {
  const names = text.split(/[\s,]+/).filter((name) => name !== '');
  const unknown = names.filter((name) => !PLATFORMS.includes(name));
  if (unknown.length > 0) throw new Error(`${unknown.join(', ')}: no platform the nightly publishes (${PLATFORMS.join(', ')})`);
  if (names.length === 0 && !none) throw new Error('no platform to publish');
  return PLATFORMS.filter((platform) => names.includes(platform));
}

// The files directly in `dir`, sorted.
async function files(dir) {
  return (await readdir(dir, { withFileTypes: true }))
    .filter((entry) => entry.isFile())
    .map(({ name }) => name)
    .sort();
}

/**
 * Renames each rpm in `dir` whose name holds a `^` to that name with `.` in
 * its place. GitHub rewrites `^` to `.` in an uploaded asset's name, so the
 * rename comes before the sums: a sum taken over the old name would never
 * check against the file as downloaded. Only the file's name changes; the
 * rpm's header keeps the true `^` version. Prints the rpms, and resolves to
 * their names.
 */
export async function dotRpmNames(dir) {
  for (const name of await files(dir)) {
    if (name.endsWith('.rpm') && name.includes('^')) {
      await rename(path.join(dir, name), path.join(dir, name.replaceAll('^', '.')));
    }
  }
  const rpms = (await files(dir)).filter((name) => name.endsWith('.rpm'));
  io.stdout(`${rpms.join('\n')}\n`);
  return rpms;
}

/**
 * Writes each of `platforms`' sums file in `dir` (platformSums): that
 * platform's packages in `dir`, in the sums' order, with their SHA-256. A
 * kind of a publishing platform with no package throws, before any sums are
 * written, since a platform publishes every kind it carries or none. A file
 * of another platform, or of none, is in no sums. Prints the sums, and
 * resolves to each platform's assets as `{ name, sha256 }`.
 */
export async function writeSums(dir, platforms) {
  const names = await files(dir);
  for (const { extension, platform } of KINDS) {
    if (platforms.includes(platform) && !names.some((name) => name.endsWith(extension))) {
      throw new Error(`${dir} holds no *${extension} asset, which ${platform} publishes`);
    }
  }
  const sums = {};
  for (const platform of platforms) {
    const assets = [];
    for (const name of names.filter((n) => platformOf(n) === platform)) {
      assets.push({ name, sha256: await sha256(createReadStream(path.join(dir, name))) });
    }
    sums[platform] = inSumsOrder(assets);
    const text = sumsText(sums[platform]);
    await writeFile(path.join(dir, platformSums(platform)), text);
    io.stdout(text);
  }
  return sums;
}

/** The assets the sums file `name` in `dir` lists, as `{ name, sha256 }`. A line it cannot read throws. */
export async function readSums(dir, name) {
  const text = await readFile(path.join(dir, name), 'utf8');
  return text
    .split('\n')
    .filter((line) => line !== '')
    .map((line) => {
      const [, sum, asset] = line.match(/^([0-9a-f]{64}) {2}(.+)$/) ?? [];
      if (asset === undefined) throw new Error(`${name} has a line that is no sum and name: ${JSON.stringify(line)}`);
      return { name: asset, sha256: sum };
    });
}

/** The media type `name` is uploaded as. */
export function mediaType(name) {
  if (name === SUMS || PLATFORMS.some((platform) => name === platformSums(platform))) return SUMS_TYPE;
  if (name === MANIFEST) return MANIFEST_TYPE;
  const kind = KINDS[kindOf(name)];
  if (kind === undefined) throw new Error(`${name} is no kind of asset the release carries`);
  return kind.type;
}
