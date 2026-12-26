import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import { capture } from '../lib/testing.mjs';
import {
  KINDS,
  MANIFEST,
  PLATFORMS,
  SUMS,
  dotRpmNames,
  inSumsOrder,
  mediaType,
  parsePlatforms,
  platformOf,
  platformSums,
  readSums,
  sumsText,
  writeSums,
} from './assets.mjs';

function tempDir() {
  return mkdtempSync(path.join(process.env.TEST_TMPDIR ?? tmpdir(), 'assets-'));
}

const sha = (text) => createHash('sha256').update(text).digest('hex');

// A directory holding `files`, each with its own name as its content.
function assetsDir(files) {
  const dir = tempDir();
  for (const name of files) writeFileSync(path.join(dir, name), name);
  return dir;
}

// One of each kind, as the legs name them, with a second deb, rpm and
// tarball that sort first.
const LEGS = [
  'rusty-photon-rp_0.1.0+nightly.202607120507.gba09dc9_amd64.deb',
  'rusty-photon-dsd-fp2_0.1.0+nightly.202607120507.gba09dc9_arm64.deb',
  'rusty-photon-rp-0.1.0^202607120507.gba09dc9-1.x86_64.rpm',
  'rusty-photon-dsd-fp2-0.1.0^202607120507.gba09dc9-1.aarch64.rpm',
  'rusty-photon-0.1.0+nightly.202607120507.gba09dc9-x64.msi',
  'rusty-photon-rp-0.1.0+nightly.202607120507.gba09dc9-aarch64-apple-darwin.tar.gz',
  'rusty-photon-dsd-fp2-0.1.0+nightly.202607120507.gba09dc9-aarch64-apple-darwin.tar.gz',
];

// --- The platforms ------------------------------------------------------------------

test('each package belongs to its platform, and nothing else to any', () => {
  assert.deepEqual(
    LEGS.map(platformOf),
    ['linux', 'linux', 'linux', 'linux', 'windows', 'macos', 'macos'],
  );
  // The names the release carries once GitHub has dot-rendered the rpms.
  assert.equal(platformOf('rusty-photon-rp-0.1.0.202607120507.gba09dc9-1.x86_64.rpm'), 'linux');
  for (const name of [SUMS, MANIFEST, ...PLATFORMS.map(platformSums), 'notes.txt', 'source.tar.gz', 'formula.rb']) {
    assert.equal(platformOf(name), undefined, name);
  }
});

test('each platform has its own sums file', () => {
  assert.deepEqual(PLATFORMS.map(platformSums), ['SHA256SUMS-linux.txt', 'SHA256SUMS-windows.txt', 'SHA256SUMS-macos.txt']);
});

test('the platforms an input names come in the release’s order, once each', () => {
  assert.deepEqual(parsePlatforms('macos linux'), ['linux', 'macos']);
  assert.deepEqual(parsePlatforms(' windows,macos  windows\n'), ['windows', 'macos']);
  assert.deepEqual(parsePlatforms('linux windows macos'), PLATFORMS);
});

test('an input naming no platform, or one that is none, is refused', () => {
  assert.throws(() => parsePlatforms('  '), /^Error: no platform to publish$/);
  // None is allowed where the caller asks for it, and a stray name still is not.
  assert.deepEqual(parsePlatforms('  ', { none: true }), []);
  assert.throws(() => parsePlatforms('bsd', { none: true }), /^Error: bsd: no platform/);
  assert.throws(() => parsePlatforms('linux, freebsd'), /^Error: freebsd: no platform the nightly publishes \(linux, windows, macos\)$/);
});

// --- The rpms' names ------------------------------------------------------------------

test('an rpm’s ^ becomes a dot in its name, and nothing else is renamed', async () => {
  const dir = assetsDir([...LEGS, 'odd^name.deb', 'two^carets^.rpm']);
  const { value, stdout } = await capture(() => dotRpmNames(dir));
  assert.deepEqual(value, [
    'rusty-photon-dsd-fp2-0.1.0.202607120507.gba09dc9-1.aarch64.rpm',
    'rusty-photon-rp-0.1.0.202607120507.gba09dc9-1.x86_64.rpm',
    'two.carets..rpm',
  ]);
  assert.equal(stdout, `${value.join('\n')}\n`);
  assert.ok(readdirSync(dir).includes('odd^name.deb'));
  // The bytes stay with the file.
  assert.equal(
    readFileSync(path.join(dir, 'rusty-photon-rp-0.1.0.202607120507.gba09dc9-1.x86_64.rpm'), 'utf8'),
    'rusty-photon-rp-0.1.0^202607120507.gba09dc9-1.x86_64.rpm',
  );
});

// --- The sums -----------------------------------------------------------------------

test('each platform’s sums list its packages kind by kind, by name within one, in sha256sum’s format', async () => {
  const dir = assetsDir([...LEGS, 'notes.txt', 'formula.rb', 'archive.gz', 'source.tar.gz']);
  mkdirSync(path.join(dir, 'a-directory.deb'));
  const { value, stdout } = await capture(() => writeSums(dir, PLATFORMS));
  const linux = [LEGS[1], LEGS[0], LEGS[3], LEGS[2]];
  const macos = [LEGS[6], LEGS[5]];
  assert.deepEqual(value, {
    linux: linux.map((name) => ({ name, sha256: sha(name) })),
    windows: [{ name: LEGS[4], sha256: sha(LEGS[4]) }],
    macos: macos.map((name) => ({ name, sha256: sha(name) })),
  });
  const text = (names) => names.map((name) => `${sha(name)}  ${name}\n`).join('');
  assert.equal(readFileSync(path.join(dir, 'SHA256SUMS-linux.txt'), 'utf8'), text(linux));
  assert.equal(readFileSync(path.join(dir, 'SHA256SUMS-windows.txt'), 'utf8'), text([LEGS[4]]));
  assert.equal(readFileSync(path.join(dir, 'SHA256SUMS-macos.txt'), 'utf8'), text(macos));
  assert.equal(stdout, text(linux) + text([LEGS[4]]) + text(macos));
  assert.equal(readdirSync(dir).includes(SUMS), false);
});

test('only the publishing platforms’ sums are written, over their own packages', async () => {
  const dir = assetsDir(LEGS);
  const { value } = await capture(() => writeSums(dir, ['windows']));
  assert.deepEqual(Object.keys(value), ['windows']);
  assert.deepEqual(
    readdirSync(dir).filter((name) => name.startsWith('SHA256SUMS')),
    ['SHA256SUMS-windows.txt'],
  );
});

test('a publishing platform missing a kind fails the sums, and none is written', async () => {
  for (const { extension, platform } of KINDS) {
    const dir = assetsDir(LEGS.filter((name) => !name.endsWith(extension)));
    await assert.rejects(
      capture(() => writeSums(dir, PLATFORMS)),
      new RegExp(`holds no \\*${extension.replaceAll('.', '\\.')} asset, which ${platform} publishes$`),
    );
    assert.equal(readdirSync(dir).some((name) => name.startsWith('SHA256SUMS')), false);
  }
});

test('a platform that does not publish needs none of its kinds', async () => {
  const dir = assetsDir(LEGS.filter((name) => !name.endsWith('.msi')));
  const { value } = await capture(() => writeSums(dir, ['linux', 'macos']));
  assert.deepEqual(Object.keys(value), ['linux', 'macos']);
});

test('the sums read back as they were written', async () => {
  const dir = assetsDir(LEGS);
  const { value } = await capture(() => writeSums(dir, PLATFORMS));
  for (const platform of PLATFORMS) assert.deepEqual(await readSums(dir, platformSums(platform)), value[platform]);
});

test('a sums line that is no sum and name is refused', async () => {
  for (const line of [`${'a'.repeat(64)} one-space.deb`, `${'A'.repeat(64)}  upper.deb`, 'garbage']) {
    const dir = tempDir();
    writeFileSync(path.join(dir, SUMS), `${line}\n`);
    await assert.rejects(readSums(dir, SUMS), /^Error: SHA256SUMS\.txt has a line that is no sum and name: /);
  }
});

test('assets sort into the sums’ order, and print as sha256sum does', () => {
  const assets = ['b.msi', 'z.deb', 'a-aarch64-apple-darwin.tar.gz', 'a.rpm', 'a.deb'].map((name) => ({ name, sha256: sha(name) }));
  const sorted = inSumsOrder(assets);
  assert.deepEqual(
    sorted.map(({ name }) => name),
    ['a.deb', 'z.deb', 'a.rpm', 'b.msi', 'a-aarch64-apple-darwin.tar.gz'],
  );
  assert.equal(sumsText(sorted.slice(0, 2)), `${sha('a.deb')}  a.deb\n${sha('z.deb')}  z.deb\n`);
  assert.equal(sumsText([]), '');
});

// --- The media types ----------------------------------------------------------------

test('each asset goes up with the media type gh gives it', () => {
  assert.equal(mediaType(LEGS[0]), 'application/x-debian-package');
  assert.equal(mediaType(LEGS[2]), 'application/x-rpm');
  assert.equal(mediaType(LEGS[4]), 'application/x-msi');
  assert.equal(mediaType(LEGS[5]), 'application/x-gtar');
  for (const name of [SUMS, ...PLATFORMS.map(platformSums)]) assert.equal(mediaType(name), 'text/plain; charset=utf-8');
  assert.equal(mediaType(MANIFEST), 'application/json');
  assert.throws(() => mediaType('notes.txt'), /^Error: notes\.txt is no kind of asset the release carries$/);
  assert.throws(() => mediaType('source.tar.gz'), /^Error: source\.tar\.gz is no kind of asset the release carries$/);
});
