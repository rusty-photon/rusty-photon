import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import { capture, serve } from '../lib/testing.mjs';
import { MANIFEST, PLATFORMS, SUMS, platformOf, writeSums } from './assets.mjs';
import { manifestText } from './plan.mjs';
import { TAG, TITLE, behind, changes, finishNightly, moveTag, publishNightly, publishRelease, releaseBody } from './publish.mjs';

function tempDir() {
  return mkdtempSync(path.join(process.env.TEST_TMPDIR ?? tmpdir(), 'publish-'));
}

const SHA = 'ba09dc9'.padEnd(40, 'a');
const OLD = 'c0ffee1'.padEnd(40, 'c');
const OLDER = 'd'.repeat(40);
const NEWER = 'e'.repeat(40);
const VERSION = '0.1.0+nightly.202607120507.gba09dc9';

const hash = (bytes) => createHash('sha256').update(bytes).digest('hex');
const digest = (bytes) => `sha256:${hash(bytes)}`;

function json(res, status, value) {
  res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(value));
}

// A fake GitHub API for repository o/r, with its uploads host on the same
// server under /uploads and its release-assets host under /storage. `tag` is
// the commit the nightly tag names (none: no tag), and `assets` the nightly
// release's assets, names or `{ name, body }` (none: no release), listed
// `perPage` to a page, each with the digest GitHub gives, which an upload
// gets too. `fail` maps a request, as `METHOD path` without the query, to the
// statuses its first answers take; an upload named in `lost` is stored before
// its first answer fails with a 502, as when the answer to a stored upload is
// lost, one named in `limited` is first refused as GitHub refuses a
// request over its secondary rate limit, asking for a wait of a second, and
// one named in `refused` is refused every time. With `renames`, an upload is
// stored under its name with each `+` as `.`.
async function fakeGitHub({ tag = OLD, assets, perPage = 100, fail = {}, lost = [], limited = [], refused = [], renames = false } = {}) {
  let next = 500;
  const stored = (name, body) => ({ id: next++, name, body, digest: digest(body) });
  const state = {
    tag,
    release: assets && {
      id: 1,
      assets: assets.map((asset) => (typeof asset === 'string' ? { name: asset } : asset)).map(({ name, body = `bytes of ${name}` }) => stored(name, body)),
    },
    uploaded: [],
  };
  const seen = {};
  const release = () => ({
    id: 1,
    tag_name: TAG,
    html_url: 'https://github.example/o/r/releases/tag/nightly',
    upload_url: `${server.url}/uploads/repos/o/r/releases/1/assets{?name,label}`,
  });
  const listing = ({ id, name, digest: sum }) => ({ id, name, digest: sum });
  const server = await serve((req, res) => {
    const url = new URL(req.url, server.url);
    const key = `${req.method} ${url.pathname}`;
    seen[key] = (seen[key] ?? 0) + 1;
    const status = fail[key]?.[seen[key] - 1];
    const asset = url.pathname.match(/^\/repos\/o\/r\/releases\/assets\/(\d+)$/)?.[1];
    const bytes = url.pathname.match(/^\/storage\/(\d+)$/)?.[1];
    if (status !== undefined) {
      json(res, status, { message: 'Server Error' });
    } else if (key === `GET /repos/o/r/git/ref/tags/${TAG}`) {
      if (state.tag) json(res, 200, { ref: `refs/tags/${TAG}`, object: { sha: state.tag, type: 'commit' } });
      else json(res, 404, { message: 'Not Found' });
    } else if (key === `PATCH /repos/o/r/git/refs/tags/${TAG}`) {
      state.tag = JSON.parse(req.body).sha;
      json(res, 200, { ref: `refs/tags/${TAG}`, object: { sha: state.tag, type: 'commit' } });
    } else if (key === 'POST /repos/o/r/git/refs') {
      state.tag = JSON.parse(req.body).sha;
      json(res, 201, { ref: `refs/tags/${TAG}`, object: { sha: state.tag, type: 'commit' } });
    } else if (key === `GET /repos/o/r/releases/tags/${TAG}`) {
      if (state.release) json(res, 200, release());
      else json(res, 404, { message: 'Not Found' });
    } else if (key === 'POST /repos/o/r/releases') {
      state.release = { id: 1, assets: [] };
      state.tag ??= JSON.parse(req.body).target_commitish;
      json(res, 201, release());
    } else if (key === 'PATCH /repos/o/r/releases/1') {
      json(res, 200, release());
    } else if (key === 'GET /repos/o/r/releases/1/assets') {
      const page = Number(url.searchParams.get('page') ?? 1);
      const items = state.release.assets.slice((page - 1) * perPage, page * perPage).map(listing);
      const headers = { 'content-type': 'application/json' };
      if (page * perPage < state.release.assets.length) {
        headers.link = `<${server.url}/repos/o/r/releases/1/assets?per_page=100&page=${page + 1}>; rel="next"`;
      }
      res.writeHead(200, headers).end(JSON.stringify(items));
    } else if (req.method === 'GET' && asset !== undefined && req.headers.accept === 'application/octet-stream') {
      res.writeHead(302, { location: `${server.url}/storage/${asset}` }).end();
    } else if (req.method === 'GET' && bytes !== undefined) {
      res.writeHead(200, { 'content-type': 'application/octet-stream' }).end(state.release.assets.find(({ id }) => id === Number(bytes)).body);
    } else if (req.method === 'DELETE' && asset !== undefined) {
      const before = state.release.assets.length;
      state.release.assets = state.release.assets.filter(({ id }) => id !== Number(asset));
      if (state.release.assets.length === before) json(res, 404, { message: 'Not Found' });
      else res.writeHead(204).end();
    } else if (key === 'POST /uploads/repos/o/r/releases/1/assets') {
      const requested = url.searchParams.get('name');
      if (refused.includes(requested)) {
        json(res, 422, { message: 'Server Error' });
        return;
      }
      if (limited.includes(requested) && seen[`limited ${requested}`] === undefined) {
        seen[`limited ${requested}`] = 1;
        res.writeHead(403, { 'content-type': 'application/json', 'retry-after': '1' }).end(JSON.stringify({ message: 'You have exceeded a secondary rate limit' }));
        return;
      }
      const name = renames ? requested.replaceAll('+', '.') : requested;
      if (state.release.assets.some((a) => a.name === name)) {
        json(res, 422, { message: 'Validation Failed', errors: [{ code: 'already_exists' }] });
        return;
      }
      const made = stored(name, req.body.toString('utf8'));
      state.release.assets.push(made);
      state.uploaded.push({ name, type: req.headers['content-type'], body: made.body, auth: req.headers.authorization });
      if (lost.includes(name) && seen[`lost ${name}`] === undefined) {
        seen[`lost ${name}`] = 1;
        json(res, 502, { message: 'Bad Gateway' });
      } else {
        json(res, 201, listing(made));
      }
    } else {
      json(res, 404, { message: 'Not Found' });
    }
  });
  server.state = state;
  return server;
}

// Each request as `METHOD path?query`.
const calls = (api) => api.requests.map((r) => `${r.method} ${r.url}`);
const bodyOf = (api, call) => JSON.parse(api.requests.find((r) => `${r.method} ${r.url}` === call).body);
const names = (api) => api.state.release.assets.map(({ name }) => name).sort();
const content = (api, name) => api.state.release.assets.find((asset) => asset.name === name)?.body;
const line = (name, body = `bytes of ${name}`) => `${hash(body)}  ${name}\n`;

// Each platform's packages at a nightly version stamped `stamp` of the commit
// `sha`, as the release carries them, the rpms' names dot-rendered.
function packages(sha, stamp = '202607110507') {
  const short = sha.slice(0, 7);
  const version = `0.1.0+nightly.${stamp}.g${short}`;
  return {
    linux: [`rusty-photon-rp_${version}_amd64.deb`, `rusty-photon-rp-0.1.0.${stamp}.g${short}-1.x86_64.rpm`],
    windows: [`rusty-photon-${version}-x64.msi`],
    macos: [`rusty-photon-rp-${version}-aarch64-apple-darwin.tar.gz`],
  };
}

const record = (sha, stamp = '202607110507') => ({ sha, version: `0.1.0+nightly.${stamp}.g${sha.slice(0, 7)}`, date: stamp.slice(0, 8) });

// The sums file of `assets`, each holding `bytes of <name>`.
const sumsOf = (assets) => assets.map((name) => line(name)).join('');

// A release published platform by platform, with `platforms`' packages,
// sums files and record, and the merged sums.
function release(platforms) {
  const assets = [];
  for (const [platform, at] of Object.entries(platforms)) {
    const own = packages(at.sha, at.version.match(/nightly\.(\d{12})/)[1])[platform];
    assets.push(...own, { name: `SHA256SUMS-${platform}.txt`, body: sumsOf(own) });
  }
  return [...assets, { name: SUMS, body: 'the old merged sums' }, { name: MANIFEST, body: manifestText(platforms) }];
}

// --- The notes --------------------------------------------------------------------------

test('the notes hold the links, a row per platform, the versions and a row per asset', () => {
  const assets = [
    { name: 'rusty-photon-rp_0.1.0+nightly.202607120507.gba09dc9_amd64.deb', sha256: 'a'.repeat(64) },
    { name: 'rusty-photon-0.1.0+nightly.202607110507.gddddddd-x64.msi', sha256: 'b'.repeat(64) },
  ];
  const platforms = { linux: { sha: SHA, version: VERSION, date: '20260712' }, windows: record(OLDER) };
  // The notes for these inputs, word for word.
  const docs = `https://github.com/o/r/blob/${SHA}/docs`;
  const expected = `Rolling nightly build of \`main\`, published platform by platform: a
platform's assets are replaced when its build passes, and the others
keep theirs, so each can be at another commit. No dated history; fetch
\`SHA256SUMS.txt\` from this release for the current filenames
(\`SHA256SUMS-<platform>.txt\` lists one platform's). Install and
channel semantics: [docs/packaging.md](${docs}/packaging.md#nightly-channel)
(Windows: [docs/packaging-windows.md](${docs}/packaging-windows.md#nightly-channel),
macOS: [docs/packaging-macos.md](${docs}/packaging-macos.md#nightly-channel)).

| Platform | Source | Built (UTC) | Nightly version |
|----------|--------|-------------|-----------------|
| Linux: debs and rpms | ${SHA} | 20260712 | \`0.1.0+nightly.202607120507.gba09dc9\` (rpm: \`0.1.0^202607120507.gba09dc9\`) |
| Windows: suite MSI | ${OLDER} | 20260711 | \`0.1.0+nightly.202607110507.gddddddd\` |
| macOS: arm64 tarballs | not published | | |

- **Nightly version**: the Debian version, the MSI filename, and the macOS tarball/formula version; the MSI's Programs & Features version renders as \`<base>.<YYDDD>\`
- **RPM version**: the Linux row's \`rpm:\` one, which \`rpm -q\` shows; the asset filenames render its \`^\` as \`.\` because GitHub rewrites it at upload
- **macOS**: don't download the tarballs by hand — \`brew tap rusty-photon/rusty-photon && brew install rusty-photon-nightly\` (the formulas point here)

| Asset | SHA-256 |
|-------|---------|
| \`rusty-photon-rp_0.1.0+nightly.202607120507.gba09dc9_amd64.deb\` | \`${'a'.repeat(64)}\` |
| \`rusty-photon-0.1.0+nightly.202607110507.gddddddd-x64.msi\` | \`${'b'.repeat(64)}\` |
`;
  assert.equal(releaseBody({ repo: 'o/r', sha: SHA, platforms, assets }), expected);
});

// --- What a publish changes -------------------------------------------------------------

// The release's assets as GitHub lists them, each with its digest.
const listed = (assets) =>
  assets.map((asset, i) => {
    const { name, body = `bytes of ${name}` } = typeof asset === 'string' ? { name: asset } : asset;
    return { id: 100 + i, name, digest: digest(body) };
  });

// What `publishing` changes in a release of `assets` (or of `listing`, as
// GitHub lists them) whose record is `published`, the new packages being
// `fresh`'s, each holding `bytes of <name>`.
function changeOf({ assets, listing = listed(assets), published = {}, publishing, fresh = packages(SHA, '202607120507') }) {
  const sums = Object.fromEntries(publishing.map((platform) => [platform, fresh[platform].map((name) => ({ name, sha256: hash(`bytes of ${name}`) }))]));
  return changes({ assets: listing, published, publishing, fresh: sums, dir: '/dist', sha: SHA, version: VERSION, date: '20260712' });
}

// This run's record of a platform, before its channel is through.
const publishing = { sha: SHA, version: VERSION, date: '20260712', incomplete: true };

test('a platform that publishes replaces its packages and sums, and the others keep theirs', () => {
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLDER) };
  const assets = release(published);
  const change = changeOf({ assets, published, publishing: ['windows'] });
  const fresh = packages(SHA, '202607120507');
  assert.deepEqual(change.deletes.map(({ name }) => name), [packages(OLD).windows[0], 'SHA256SUMS-windows.txt', SUMS]);
  assert.deepEqual(change.uploads.slice(0, 2), [
    { name: fresh.windows[0], file: path.join('/dist', fresh.windows[0]) },
    { name: 'SHA256SUMS-windows.txt', file: path.join('/dist', 'SHA256SUMS-windows.txt') },
  ]);
  // The merged sums: the kept platforms' packages by GitHub's digests, the
  // publishing one's by its own sums, platform by platform.
  const old = packages(OLD);
  assert.deepEqual(change.uploads.slice(2), [
    { name: SUMS, body: sumsOf([...old.linux, fresh.windows[0], ...packages(OLDER).macos]) },
  ]);
  // The publishing platform stays incomplete until its channel is through.
  assert.deepEqual(change.record, { linux: record(OLD), windows: publishing, macos: record(OLDER) });
  assert.equal(change.oldManifest.name, MANIFEST);
  // The kept macOS sums file's SHA-256, as the release has it.
  assert.deepEqual(change.sumsSha256, { linux: hash(sumsOf(old.linux)), macos: hash(sumsOf(packages(OLDER).macos)) });
});

test('the merged sums list every platform’s packages, kind by kind, and nothing else', () => {
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLD) };
  const change = changeOf({ assets: release(published), published, publishing: ['linux', 'macos'] });
  const fresh = packages(SHA, '202607120507');
  assert.deepEqual(
    change.sums.map(({ name }) => name),
    [fresh.linux[0], fresh.linux[1], packages(OLD).windows[0], fresh.macos[0]],
  );
});

test('a release from before the record gets a sums file for each kept platform, from GitHub’s digests', () => {
  const old = packages(OLD);
  const assets = [...old.linux, ...old.windows, ...old.macos, { name: SUMS, body: 'every platform' }];
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLD) };
  const change = changeOf({ assets, published, publishing: ['linux', 'windows'] });
  assert.deepEqual(change.deletes.map(({ name }) => name), [...old.linux, ...old.windows, SUMS]);
  assert.deepEqual(
    change.uploads.filter(({ name }) => name === 'SHA256SUMS-macos.txt'),
    [{ name: 'SHA256SUMS-macos.txt', body: sumsOf(old.macos) }],
  );
  // The SHA-256 of the macOS sums as this publish uploads them, which the
  // meta-formula is pointed at.
  assert.deepEqual(change.sumsSha256, { macos: hash(sumsOf(old.macos)) });
  assert.equal(change.oldManifest, undefined);
});

test('anything that is no platform’s goes, and a platform never published stays out of the record', () => {
  const published = { linux: record(OLD) };
  const assets = [...release(published), 'notes.txt', 'source.tar.gz'];
  const change = changeOf({ assets, published, publishing: ['windows'] });
  assert.deepEqual(change.deletes.map(({ name }) => name), [SUMS, 'notes.txt', 'source.tar.gz']);
  assert.deepEqual(Object.keys(change.record), ['linux', 'windows']);
  // A kept platform with no packages gets no sums file.
  assert.equal(change.uploads.some(({ name }) => name === 'SHA256SUMS-macos.txt'), false);
});

test('a kept platform a publish left incomplete keeps its assets, but no sums list them and it stays incomplete', () => {
  // Linux's publish at OLDER failed part way: its debs are up, its rpms are not.
  const half = packages(OLDER).linux.slice(0, 1);
  const published = { linux: { ...record(OLDER), incomplete: true }, macos: record(OLD) };
  const assets = [...half, ...release({ macos: record(OLD) })];
  const change = changeOf({ assets, published, publishing: ['windows'] });
  assert.equal(change.deletes.some(({ name }) => half.includes(name)), false);
  assert.equal(change.uploads.some(({ name }) => name === 'SHA256SUMS-linux.txt'), false);
  assert.equal(change.sums.some(({ name }) => half.includes(name)), false);
  assert.deepEqual(change.record.linux, { ...record(OLDER), incomplete: true });
  assert.deepEqual(change.record.macos, record(OLD));
});

test('a kept package GitHub gives no SHA-256 for leaves its platform out of the sums, incomplete, and the publish goes on', () => {
  const published = { linux: record(OLD), windows: record(OLD) };
  const listing = listed(release(published)).map((asset) => (asset.name.endsWith('.deb') ? { ...asset, digest: null } : asset));
  const change = changeOf({ listing, published, publishing: ['windows'] });
  assert.deepEqual(change.record.linux, { ...record(OLD), incomplete: true });
  assert.equal(change.sums.some(({ name }) => platformOf(name) === 'linux'), false);
  assert.equal(change.deletes.some(({ name }) => platformOf(name) === 'linux'), false);
  assert.equal(change.sumsSha256.linux, undefined);
});

test('a platform the record has complete at this nightly or a newer one is not published again', () => {
  const now = { sha: SHA, version: VERSION, date: '20260712' };
  const published = { linux: now, windows: record(NEWER, '202607130507'), macos: record(OLD) };
  assert.deepEqual(behind({ platforms: PLATFORMS, published, version: VERSION }), ['macos']);
  assert.deepEqual(behind({ platforms: ['windows', 'macos'], published: {}, version: VERSION }), ['windows', 'macos']);
  // A recorded version without a stamp is older than any.
  assert.deepEqual(behind({ platforms: ['linux'], published: { linux: { ...now, version: '0.1.0' } }, version: VERSION }), ['linux']);
  assert.throws(() => behind({ platforms: ['linux'], published: {}, version: '0.1.0' }), /^Error: the nightly version, "0\.1\.0", has no \+nightly\.<stamp>$/);
});

test('a platform this nightly left incomplete is published again, and one a newer nightly left incomplete is not', () => {
  const published = { linux: publishing, windows: { ...record(NEWER, '202607130507'), incomplete: true } };
  assert.deepEqual(behind({ platforms: ['linux', 'windows'], published, version: VERSION }), ['linux']);
});

// --- The tag ------------------------------------------------------------------------

test('a nightly tag elsewhere is moved to the commit by force', async (t) => {
  const api = await fakeGitHub();
  t.after(api.close);
  const { stdout } = await capture(() => moveTag({ api: api.url, repo: 'o/r', token: 'tok', sha: SHA }));
  assert.deepEqual(calls(api), [`GET /repos/o/r/git/ref/tags/${TAG}`, `PATCH /repos/o/r/git/refs/tags/${TAG}`]);
  assert.deepEqual(bodyOf(api, `PATCH /repos/o/r/git/refs/tags/${TAG}`), { sha: SHA, force: true });
  assert.equal(api.requests[1].headers.authorization, 'Bearer tok');
  assert.equal(api.state.tag, SHA);
  assert.equal(stdout, `The nightly tag is at ${SHA}.\n`);
});

test('no nightly tag is made, lightweight, at the commit', async (t) => {
  const api = await fakeGitHub({ tag: null });
  t.after(api.close);
  await capture(() => moveTag({ api: api.url, repo: 'o/r', token: 'tok', sha: SHA }));
  assert.deepEqual(calls(api), [`GET /repos/o/r/git/ref/tags/${TAG}`, 'POST /repos/o/r/git/refs']);
  assert.deepEqual(bodyOf(api, 'POST /repos/o/r/git/refs'), { ref: `refs/tags/${TAG}`, sha: SHA });
});

test('moving the tag is sent again after a 5xx, and making it is not', async (t) => {
  const moved = await fakeGitHub({ fail: { [`PATCH /repos/o/r/git/refs/tags/${TAG}`]: [502] } });
  t.after(moved.close);
  await capture(() => moveTag({ api: moved.url, repo: 'o/r', token: 'tok', sha: SHA, delayMs: 1 }));
  assert.equal(moved.state.tag, SHA);
  const made = await fakeGitHub({ tag: null, fail: { 'POST /repos/o/r/git/refs': [502] } });
  t.after(made.close);
  await assert.rejects(capture(() => moveTag({ api: made.url, repo: 'o/r', token: 'tok', sha: SHA, delayMs: 1 })), /^Error: Making the nightly tag at \w+ failed/);
  assert.equal(calls(made).filter((c) => c === 'POST /repos/o/r/git/refs').length, 1);
});

// --- The release --------------------------------------------------------------------

// Files to upload, in a fresh directory.
function files(list) {
  const dir = tempDir();
  return list.map((name) => {
    writeFileSync(path.join(dir, name), `bytes of ${name}`);
    return { name, file: path.join(dir, name) };
  });
}

const NEW = ['new.deb', 'new.x86_64.rpm', 'new.msi', 'new-aarch64-apple-darwin.tar.gz'];

// The change that deletes `goes` (names) of the fake's release, uploads
// `uploads` and replaces the manifest with `record`.
function change(api, { goes = [], uploads = files(NEW), record: kept = { windows: publishing } } = {}) {
  const assets = api.state.release?.assets ?? [];
  return {
    deletes: assets.filter(({ name }) => goes.includes(name)),
    uploads,
    record: kept,
    oldManifest: assets.find(({ name }) => name === MANIFEST),
  };
}

async function publish(api, options = {}) {
  const found = api.state.release ? { id: 1, html_url: 'https://github.example/o/r/releases/tag/nightly', upload_url: `${api.url}/uploads/repos/o/r/releases/1/assets{?name,label}` } : undefined;
  return capture(() =>
    publishRelease({ api: api.url, repo: 'o/r', token: 'tok', release: found, sha: SHA, body: 'the notes', change: change(api, options), delayMs: 1, ...options.extra }),
  );
}

test('the release gets the record first, then loses what goes, then gets the new assets, then its notes', async (t) => {
  const api = await fakeGitHub({ assets: ['old-a.deb', 'old-b.rpm', 'kept.msi', SUMS, MANIFEST] });
  t.after(api.close);
  const { stdout } = await publish(api, { goes: ['old-a.deb', 'old-b.rpm', SUMS] });
  const made = calls(api);
  const deletes = made.flatMap((c, i) => (c.startsWith('DELETE ') ? [i] : []));
  const uploads = made.flatMap((c, i) => (c.startsWith('POST /uploads/') ? [i] : []));
  const rewrite = made.indexOf('PATCH /repos/o/r/releases/1');
  // The manifest's delete and upload, then three deletes, then four
  // uploads, then the notes.
  assert.equal(deletes.length, 4);
  assert.equal(uploads.length, 5);
  assert.equal(made[uploads[0]], `POST /uploads/repos/o/r/releases/1/assets?name=${MANIFEST}`);
  assert.ok(deletes[0] < uploads[0] && uploads[0] < Math.min(...deletes.slice(1)));
  assert.ok(Math.max(...deletes) < Math.min(...uploads.slice(1)));
  assert.ok(Math.max(...uploads) < rewrite);
  assert.deepEqual(bodyOf(api, 'PATCH /repos/o/r/releases/1'), { name: TITLE, body: 'the notes', prerelease: true });
  assert.deepEqual(names(api), [...NEW, 'kept.msi', MANIFEST].sort());
  assert.equal(content(api, MANIFEST), manifestText({ windows: publishing }));
  assert.deepEqual(
    api.state.uploaded.map(({ name, type, auth }) => [name, type, auth]).sort(),
    [
      ['new-aarch64-apple-darwin.tar.gz', 'application/x-gtar', 'Bearer tok'],
      ['new.deb', 'application/x-debian-package', 'Bearer tok'],
      ['new.msi', 'application/x-msi', 'Bearer tok'],
      ['new.x86_64.rpm', 'application/x-rpm', 'Bearer tok'],
      [MANIFEST, 'application/json', 'Bearer tok'],
    ],
  );
  assert.match(stdout, /^Recorded windows \(incomplete\) in nightly-platforms\.json\.\nDeleted 3 asset\(s\) the publish replaces\.\n/);
  assert.match(stdout, /Uploaded 4 asset\(s\) to https:\/\/github\.example\/o\/r\/releases\/tag\/nightly\n$/);
});

test('an upload given its text uploads that text', async (t) => {
  const api = await fakeGitHub({ assets: [] });
  t.after(api.close);
  await publish(api, { uploads: [{ name: SUMS, body: 'the merged sums\n' }] });
  assert.equal(content(api, SUMS), 'the merged sums\n');
  assert.equal(api.state.uploaded.find(({ name }) => name === SUMS).type, 'text/plain; charset=utf-8');
});

test('no release yet makes one on the tag at the commit, as a prerelease with its notes, and deletes nothing', async (t) => {
  const api = await fakeGitHub({ tag: null });
  t.after(api.close);
  await publish(api);
  assert.deepEqual(bodyOf(api, 'POST /repos/o/r/releases'), { tag_name: TAG, target_commitish: SHA, name: TITLE, body: 'the notes', prerelease: true });
  assert.equal(calls(api).some((c) => c.startsWith('DELETE ') || c.startsWith('PATCH ')), false);
  assert.deepEqual(names(api), [...NEW, MANIFEST].sort());
});

test('making the release is sent once, and rewriting it again after a 5xx', async (t) => {
  const made = await fakeGitHub({ fail: { 'POST /repos/o/r/releases': [502] } });
  t.after(made.close);
  await assert.rejects(publish(made), /^Error: Making the nightly release failed/);
  assert.equal(calls(made).filter((c) => c === 'POST /repos/o/r/releases').length, 1);
  const rewritten = await fakeGitHub({ assets: [], fail: { 'PATCH /repos/o/r/releases/1': [503] } });
  t.after(rewritten.close);
  await publish(rewritten);
  assert.equal(calls(rewritten).filter((c) => c === 'PATCH /repos/o/r/releases/1').length, 2);
});

test('a failed upload leaves the platform incomplete in the record, so the next run builds it again', async (t) => {
  const api = await fakeGitHub({ assets: ['old.msi', MANIFEST], refused: ['new.msi'] });
  t.after(api.close);
  await assert.rejects(publish(api, { goes: ['old.msi'], uploads: files(['new.msi']) }), /^Error: Uploading new\.msi failed/);
  assert.equal(content(api, MANIFEST), manifestText({ windows: publishing }));
  assert.equal(calls(api).includes('PATCH /repos/o/r/releases/1'), false);
});

test('an upload whose answer was lost is retried, once what it left under its name is deleted', async (t) => {
  const api = await fakeGitHub({ assets: [], lost: ['new.msi'], perPage: 2 });
  t.after(api.close);
  const { stdout } = await publish(api);
  assert.deepEqual(names(api), [...NEW, MANIFEST].sort());
  assert.equal(api.state.uploaded.filter(({ name }) => name === 'new.msi').length, 2);
  assert.equal(calls(api).filter((c) => c.startsWith('DELETE ')).length, 1);
  assert.match(stdout, /upload new\.msi: attempt 1 of 3 failed/);
});

test('an upload over the rate limit waits as long as GitHub asks, then is retried', async (t) => {
  const api = await fakeGitHub({ assets: [], limited: ['new.deb'] });
  t.after(api.close);
  const { stdout } = await publish(api, { uploads: files(['new.deb']) });
  assert.deepEqual(names(api), ['new.deb', MANIFEST].sort());
  assert.match(stdout, /upload new\.deb: attempt 1 of 3 failed \(.*\); retrying in 1000 ms\n/);
});

test('an upload GitHub refuses is not retried, and fails the publish', async (t) => {
  const api = await fakeGitHub({ assets: ['new.deb'], refused: ['new.deb'] });
  t.after(api.close);
  await assert.rejects(publish(api, { uploads: files(['new.deb']) }), /^Error: Uploading new\.deb failed \(GitHub answered: .*Server Error/);
  assert.equal(calls(api).filter((c) => c === 'POST /uploads/repos/o/r/releases/1/assets?name=new.deb').length, 1);
});

test('a failed upload starts no further upload', async (t) => {
  const many = files(Array.from({ length: 12 }, (_, i) => `asset-${String(i).padStart(2, '0')}.deb`));
  const api = await fakeGitHub({ assets: [], refused: many.map(({ name }) => name) });
  t.after(api.close);
  await assert.rejects(publish(api, { uploads: many }), /^Error: Uploading asset-\d+\.deb failed/);
  // The five under way at once end; none of the other seven starts.
  assert.ok(calls(api).filter((c) => c.startsWith('POST /uploads/') && !c.endsWith(MANIFEST)).length < many.length);
});

test('an upload GitHub stores under another name fails, since the sums would not list it', async (t) => {
  const api = await fakeGitHub({ assets: [], renames: true });
  t.after(api.close);
  await assert.rejects(publish(api, { uploads: files(['a+b.deb']) }), /^Error: GitHub named the upload of a\+b\.deb a\.b\.deb, which the sums do not list$/);
});

test('an old asset already gone when its delete arrives is no error', async (t) => {
  const api = await fakeGitHub({ assets: ['old.deb'] });
  t.after(api.close);
  const goes = change(api, { goes: ['old.deb'] });
  api.state.release.assets = [];
  await capture(() =>
    publishRelease({ api: api.url, repo: 'o/r', token: 'tok', release: { id: 1, html_url: 'x', upload_url: `${api.url}/uploads/repos/o/r/releases/1/assets{?name,label}` }, sha: SHA, body: 'n', change: goes, delayMs: 1 }),
  );
  assert.equal(calls(api).filter((c) => c.startsWith('DELETE ')).length, 1);
  assert.ok(api.state.uploaded.some(({ name }) => name === 'new.deb'));
});

// --- The whole publish ---------------------------------------------------------------

// A directory holding the new packages of `platforms` and their sums files.
async function built(platforms) {
  const dir = tempDir();
  const fresh = packages(SHA, '202607120507');
  for (const platform of platforms) for (const name of fresh[platform]) writeFileSync(path.join(dir, name), `bytes of ${name}`);
  await capture(() => writeSums(dir, platforms));
  return dir;
}

function publishAll(api, dir, platforms) {
  return capture(() => publishNightly({ api: api.url, repo: 'o/r', token: 'tok', sha: SHA, date: '20260712', version: VERSION, dir, platforms, delayMs: 1 }));
}

function finishAll(api, platforms, version = VERSION) {
  return capture(() => finishNightly({ api: api.url, repo: 'o/r', token: 'tok', version, platforms, delayMs: 1 }));
}

const now = { sha: SHA, version: VERSION, date: '20260712' };

test('the publish replaces only the passing platform’s assets, keeps the others’, and records each one’s commit', async (t) => {
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLDER) };
  const api = await fakeGitHub({ assets: release(published) });
  t.after(api.close);
  const macosSums = api.state.release.assets.find(({ name }) => name === 'SHA256SUMS-macos.txt');
  const { value, stdout } = await publishAll(api, await built(['windows']), ['windows']);
  const old = packages(OLD);
  const fresh = packages(SHA, '202607120507');
  assert.deepEqual(value, { published: ['windows'], sumsSha256: { linux: hash(sumsOf(old.linux)), macos: hash(sumsOf(packages(OLDER).macos)) } });
  assert.deepEqual(
    names(api),
    [...old.linux, 'SHA256SUMS-linux.txt', ...fresh.windows, 'SHA256SUMS-windows.txt', ...packages(OLDER).macos, 'SHA256SUMS-macos.txt', SUMS, MANIFEST].sort(),
  );
  // The kept platforms' assets are neither deleted nor uploaded again: the
  // macOS sums the meta-formula pins keep their bytes.
  assert.equal(api.state.release.assets.find(({ name }) => name === 'SHA256SUMS-macos.txt').id, macosSums.id);
  assert.deepEqual(api.state.uploaded.map(({ name }) => name).sort(), [...fresh.windows, 'SHA256SUMS-windows.txt', SUMS, MANIFEST].sort());
  assert.equal(content(api, 'SHA256SUMS-windows.txt'), sumsOf(fresh.windows));
  assert.equal(content(api, SUMS), sumsOf([...old.linux, ...fresh.windows, ...packages(OLDER).macos]));
  // Windows stays incomplete until its finish.
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { ...published, windows: publishing });
  // The record goes up before anything else changes (the old one's delete
  // comes first), and the tag moves last.
  const made = calls(api);
  const recorded = made.indexOf(`POST /uploads/repos/o/r/releases/1/assets?name=${MANIFEST}`);
  const deletes = made.flatMap((c, i) => (c.startsWith('DELETE ') ? [i] : []));
  assert.ok(deletes[0] < recorded && recorded < Math.min(...deletes.slice(1)));
  assert.ok(recorded < made.findIndex((c) => c.startsWith('POST /uploads/') && !c.endsWith(MANIFEST)));
  assert.ok(made.indexOf('PATCH /repos/o/r/releases/1') < made.indexOf(`PATCH /repos/o/r/git/refs/tags/${TAG}`));
  assert.equal(api.state.tag, SHA);
  // The notes show Windows as published, which its assets are.
  const { body } = bodyOf(api, 'PATCH /repos/o/r/releases/1');
  assert.match(body, new RegExp(`^\\| Linux: debs and rpms \\| ${OLD} \\| 20260711 \\|`, 'm'));
  assert.match(body, new RegExp(`^\\| Windows: suite MSI \\| ${SHA} \\| 20260712 \\| \`${VERSION.replaceAll('.', '\\.').replace('+', '\\+')}\` \\|$`, 'm'));
  assert.match(body, new RegExp(`^\\| macOS: arm64 tarballs \\| ${OLDER} \\|`, 'm'));
  assert.match(body, /^\| `rusty-photon-rp-0\.1\.0\+nightly\.202607110507\.gddddddd-aarch64-apple-darwin\.tar\.gz` \| `[0-9a-f]{64}` \|$/m);
  assert.doesNotMatch(body, /SHA256SUMS[-.\w]*` \||unfinished/);
  assert.match(stdout, new RegExp(`^Publishing windows at ${SHA}; keeping linux \\(at ${OLD}\\), macos \\(at ${OLDER}\\)\\.\n`));
});

test('the finish records the platforms whose channel is through complete, and leaves the others incomplete', async (t) => {
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLD) };
  const api = await fakeGitHub({ assets: release(published) });
  t.after(api.close);
  await publishAll(api, await built(['linux', 'windows']), ['linux', 'windows']);
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { linux: publishing, windows: publishing, macos: record(OLD) });
  // Linux's R2 push failed: only Windows finishes.
  const { value } = await finishAll(api, ['windows']);
  assert.deepEqual(value, ['windows']);
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { linux: publishing, windows: now, macos: record(OLD) });
});

test('a finish of a platform the record has at another nightly, or of none, changes nothing', async (t) => {
  const published = { linux: record(OLD), windows: { ...record(NEWER, '202607130507'), incomplete: true } };
  const api = await fakeGitHub({ assets: release(published) });
  t.after(api.close);
  const { value, stdout } = await finishAll(api, ['linux', 'windows']);
  // Linux is complete at another nightly; Windows belongs to a newer run.
  assert.deepEqual(value, []);
  assert.match(stdout, /^Not finishing linux: the release has it at 0\.1\.0\+nightly\.202607110507\.gc0ffee1, not /m);
  assert.equal(calls(api).some((c) => !c.startsWith('GET ')), false);
  assert.deepEqual((await finishAll(api, [])).value, []);
});

test('a platform already complete at this nightly finishes without a write', async (t) => {
  const api = await fakeGitHub({ assets: release({ windows: now }) });
  t.after(api.close);
  assert.deepEqual((await finishAll(api, ['windows'])).value, ['windows']);
  assert.equal(calls(api).some((c) => !c.startsWith('GET ')), false);
});

test('a publish that fails part way leaves its platform incomplete, which the next publish of another neither lists nor trips on', async (t) => {
  const published = { linux: record(OLD), windows: record(OLD), macos: record(OLD) };
  const api = await fakeGitHub({ assets: release(published), refused: [packages(SHA, '202607120507').linux[1]] });
  t.after(api.close);
  // Linux's rpm is refused: its debs are up, its old assets gone.
  await assert.rejects(publishAll(api, await built(['linux']), ['linux']), /^Error: Uploading \S+\.rpm failed/);
  assert.equal(api.state.tag, OLD);
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { ...published, linux: publishing });
  // A half-made upload GitHub gives no digest for.
  api.state.release.assets.push({ id: 999, name: 'rusty-photon-x-0.1.0.202607120507.gba09dc9-1.aarch64.rpm', body: '', digest: null });
  const linux = api.state.release.assets.filter(({ name }) => platformOf(name) === 'linux').map(({ name }) => name);
  // The next night, Windows publishes and Linux fails its build.
  const next = '0.1.0+nightly.202607130507.gba09dc9';
  const dir = tempDir();
  const msi = 'rusty-photon-0.1.0+nightly.202607130507.gba09dc9-x64.msi';
  writeFileSync(path.join(dir, msi), `bytes of ${msi}`);
  await capture(() => writeSums(dir, ['windows']));
  await capture(() => publishNightly({ api: api.url, repo: 'o/r', token: 'tok', sha: SHA, date: '20260713', version: next, dir, platforms: ['windows'], delayMs: 1 }));
  assert.equal(content(api, SUMS), sumsOf([msi, ...packages(OLD).macos]));
  assert.ok(linux.every((name) => names(api).includes(name)));
  const record1 = JSON.parse(content(api, MANIFEST));
  assert.deepEqual(record1.linux, publishing);
  const { body } = bodyOf(api, 'PATCH /repos/o/r/releases/1');
  assert.match(body, new RegExp(`^\\| Linux: debs and rpms \\| ${SHA} \\(unfinished: the next run publishes it again, and the sums leave its assets out\\) \\|`, 'm'));
});

test('the first publish over a release from before the record keeps a platform at the tag’s commit', async (t) => {
  const old = packages(OLD);
  const api = await fakeGitHub({ tag: OLD, assets: [...old.linux, ...old.windows, ...old.macos, SUMS] });
  t.after(api.close);
  const { value } = await publishAll(api, await built(['linux', 'windows']), ['linux', 'windows']);
  const fresh = packages(SHA, '202607120507');
  assert.equal(content(api, 'SHA256SUMS-macos.txt'), sumsOf(old.macos));
  assert.equal(value.sumsSha256.macos, hash(sumsOf(old.macos)));
  assert.equal(content(api, SUMS), sumsOf([...fresh.linux, ...fresh.windows, ...old.macos]));
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { linux: publishing, windows: publishing, macos: record(OLD) });
  assert.equal(api.state.tag, SHA);
});

test('the first publish makes the release and its record', async (t) => {
  const api = await fakeGitHub({ tag: null });
  t.after(api.close);
  await publishAll(api, await built(['linux', 'windows', 'macos']), ['linux', 'windows', 'macos']);
  const fresh = packages(SHA, '202607120507');
  assert.equal(content(api, SUMS), sumsOf([...fresh.linux, ...fresh.windows, ...fresh.macos]));
  assert.deepEqual(Object.keys(JSON.parse(content(api, MANIFEST))), ['linux', 'windows', 'macos']);
  assert.equal(api.state.tag, SHA);
});

test('a re-run of the failed leg publishes its platform alone, and not those this run published', async (t) => {
  const published = { linux: now, windows: now, macos: record(OLD) };
  const api = await fakeGitHub({ tag: SHA, assets: release(published) });
  t.after(api.close);
  const { value, stdout } = await publishAll(api, await built(['macos']), PLATFORMS);
  assert.deepEqual(value.published, ['macos']);
  const fresh = packages(SHA, '202607120507');
  assert.deepEqual(api.state.uploaded.map(({ name }) => name).sort(), [...fresh.macos, 'SHA256SUMS-macos.txt', SUMS, MANIFEST].sort());
  assert.equal(calls(api).filter((c) => c.startsWith('DELETE ')).length, 4);
  assert.deepEqual(JSON.parse(content(api, MANIFEST)), { linux: now, windows: now, macos: publishing });
  assert.equal(api.state.tag, SHA);
  assert.match(stdout, new RegExp(`^Not publishing linux: the release has it at ${VERSION.replaceAll('.', '\\.').replace('+', '\\+')}, no older than`, 'm'));
});

test('a re-run publishes again a platform this run left incomplete', async (t) => {
  const published = { linux: publishing, windows: now };
  const api = await fakeGitHub({ tag: SHA, assets: release(published) });
  t.after(api.close);
  const { value } = await publishAll(api, await built(['linux']), ['linux', 'windows']);
  assert.deepEqual(value.published, ['linux']);
});

test('a re-run of an older run puts no older build back over a newer one, and leaves the tag', async (t) => {
  const published = { linux: record(OLD), windows: record(NEWER, '202607130507'), macos: record(OLD) };
  const api = await fakeGitHub({ tag: NEWER, assets: release(published) });
  t.after(api.close);
  const { value, stdout } = await publishAll(api, await built(['macos']), ['windows', 'macos']);
  assert.deepEqual(value.published, ['macos']);
  assert.ok(names(api).includes(packages(NEWER, '202607130507').windows[0]));
  assert.deepEqual(JSON.parse(content(api, MANIFEST)).windows, record(NEWER, '202607130507'));
  assert.equal(api.state.tag, NEWER);
  assert.match(stdout, /The nightly tag stays: the release holds a newer nightly than this one\.\n$/);
});

test('a run whose every platform the release has complete at this nightly or a newer one changes nothing', async (t) => {
  const api = await fakeGitHub({ tag: SHA, assets: release({ linux: now, windows: record(NEWER, '202607130507') }) });
  t.after(api.close);
  const { value } = await publishAll(api, tempDir(), ['linux', 'windows']);
  assert.deepEqual(value, { published: [], sumsSha256: {} });
  assert.equal(calls(api).some((c) => !c.startsWith('GET ')), false);
});

test('a commit that is no full SHA, or no platform, is refused before anything is published', async (t) => {
  const api = await fakeGitHub();
  t.after(api.close);
  await assert.rejects(
    publishNightly({ api: api.url, repo: 'o/r', token: 'tok', sha: 'ba09dc9', date: '20260712', version: VERSION, dir: tempDir(), platforms: ['linux'] }),
    /^Error: the packaged commit, "ba09dc9", is not a SHA-1 in lowercase hex$/,
  );
  await assert.rejects(
    publishNightly({ api: api.url, repo: 'o/r', token: 'tok', sha: SHA, date: '20260712', version: VERSION, dir: tempDir(), platforms: [] }),
    /^Error: no platform to publish$/,
  );
  assert.equal(api.requests.length, 0);
});
