import assert from 'node:assert/strict';
import { test } from 'node:test';

import { capture, serve } from '../lib/testing.mjs';
import { MANIFEST } from './assets.mjs';
import {
  manifestText,
  nightlyVersion,
  parseManifest,
  plan,
  publishedNightly,
  readNightly,
  recordFromTag,
  workspaceVersion,
} from './plan.mjs';

const HEAD = 'ba09dc9'.padEnd(40, 'a');
const OTHER = 'c0ffee1'.padEnd(40, 'c');
const OLDER = 'd'.repeat(40);
const TAG = 't'.repeat(40);
const OUTER = 'o'.repeat(40);

// The root Cargo.toml's shape: the members, then the version, then a
// dependency's own version, indented or in a table of its own.
const CARGO_TOML = [
  '[workspace]',
  'members = [',
  '  "crates/rp-fits",',
  ']',
  '',
  '[workspace.package]',
  'version = "0.1.0"',
  'edition = "2024"',
  '',
  '[workspace.dependencies.serde]',
  'version = "1.0.228"',
  '',
].join('\n');

const NOW = new Date('2026-07-12T05:07:59.999Z');

function json(res, status, value) {
  res.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(value));
}

// A fake GitHub API for repository o/r, where `refs` maps a ref's path under
// git/ref/ to the object it names (none: 404), as GitHub answers it, and
// `tags` maps an annotated tag's sha to the object it tags. `assets` are the
// nightly release's (`{ name, body }`; none: no release), listed `perPage` to
// a page, each downloaded through a redirect to a fake storage server, as
// GitHub's API redirects to its release-assets host. `status`, when given,
// answers every request.
async function fakeGitHub(t, { refs = {}, tags = {}, assets, perPage = 100, status } = {}) {
  const listed = (assets ?? []).map(({ name, body = '' }, i) => ({ id: 100 + i, name, body }));
  const storage = await serve((req, res) => {
    const asset = listed.find(({ id }) => req.url === `/${id}`);
    res.writeHead(200, { 'content-type': 'application/octet-stream' }).end(asset.body);
  });
  t.after(storage.close);
  const server = await serve((req, res) => {
    const url = new URL(req.url, server.url);
    const ref = url.pathname.match(/^\/repos\/o\/r\/git\/ref\/(.+)$/)?.[1];
    const tag = url.pathname.match(/^\/repos\/o\/r\/git\/tags\/(\w+)$/)?.[1];
    const asset = url.pathname.match(/^\/repos\/o\/r\/releases\/assets\/(\d+)$/)?.[1];
    if (status !== undefined) {
      json(res, status, { message: 'Bad credentials' });
    } else if (ref !== undefined && refs[ref]) {
      json(res, 200, { ref: `refs/${ref}`, object: refs[ref] });
    } else if (tag !== undefined && tags[tag]) {
      json(res, 200, { sha: tag, tag: 'nightly', object: tags[tag] });
    } else if (url.pathname === '/repos/o/r/releases/tags/nightly' && assets) {
      json(res, 200, { id: 1, tag_name: 'nightly', prerelease: true });
    } else if (url.pathname === '/repos/o/r/releases/1/assets' && assets) {
      const page = Number(url.searchParams.get('page') ?? 1);
      const headers = { 'content-type': 'application/json' };
      if (page * perPage < listed.length) {
        headers.link = `<${server.url}/repos/o/r/releases/1/assets?per_page=100&page=${page + 1}>; rel="next"`;
      }
      res.writeHead(200, headers).end(JSON.stringify(listed.slice((page - 1) * perPage, page * perPage).map(({ id, name }) => ({ id, name }))));
    } else if (asset !== undefined && req.headers.accept === 'application/octet-stream') {
      res.writeHead(302, { location: `${storage.url}/${asset}` }).end();
    } else {
      json(res, 404, { message: 'Not Found', status: '404' });
    }
  });
  t.after(server.close);
  return server;
}

const commit = (sha) => ({ sha, type: 'commit' });
const annotated = (sha) => ({ sha, type: 'tag' });
const paths = (api) => api.requests.map((r) => `${r.method} ${r.url}`);

// Each platform's packages at the nightly version of `short`, as a release
// published before the record existed holds them.
function packages(short) {
  const version = `0.1.0+nightly.202612231209.g${short}`;
  return [
    `rusty-photon-rp-0.1.0.202612231209.g${short}-1.x86_64.rpm`,
    `rusty-photon-rp_${version}_amd64.deb`,
    `rusty-photon-${version}-x64.msi`,
    `rusty-photon-rp-${version}-aarch64-apple-darwin.tar.gz`,
  ].map((name) => ({ name }));
}

const record = (sha, stamp = '202607110507') => ({ sha, version: `0.1.0+nightly.${stamp}.g${sha.slice(0, 7)}`, date: stamp.slice(0, 8) });

// A release whose record is `platforms`.
const recorded = (platforms) => [...packages('c0ffee1'), { name: MANIFEST, body: manifestText(platforms) }];

function planWith(api, options = {}) {
  return capture(() => plan({ api: api.url, repo: 'o/r', token: 'tok', head: HEAD, cargoToml: CARGO_TOML, now: NOW, delayMs: 1, ...options }));
}

// --- The version -------------------------------------------------------------------

test('the workspace version is the first version line in the first column', () => {
  assert.equal(workspaceVersion(CARGO_TOML), '0.1.0');
  assert.equal(workspaceVersion('[package]\n  version = "9.9.9"\nversion = "0.2.0"\n'), '0.2.0');
  assert.equal(workspaceVersion('[workspace.package]\r\nversion = "0.3.0"\r\n'), '0.3.0');
});

test('a Cargo.toml with no version line is an error', () => {
  for (const text of ['[workspace]\nmembers = []\n', 'version="0.1.0"\n', 'version = 0.1.0\n']) {
    assert.throws(() => workspaceVersion(text), /^Error: could not read the workspace version from Cargo\.toml$/);
  }
});

test('the nightly version stamps the UTC minute, truncated, and the short commit', () => {
  assert.deepEqual(nightlyVersion({ base: '0.1.0', now: NOW, short: 'ba09dc9' }), {
    date: '20260712',
    version: '0.1.0+nightly.202607120507.gba09dc9',
  });
  // A time zone the runner's clock might be in does not move it.
  assert.deepEqual(nightlyVersion({ base: '1.2.3', now: new Date('2026-12-31T23:59:00-02:00'), short: 'abcdef0' }), {
    date: '20270101',
    version: '1.2.3+nightly.202701010159.gabcdef0',
  });
});

// --- The nightly tag ---------------------------------------------------------------------

test('a lightweight nightly tag names its commit', async (t) => {
  const api = await fakeGitHub(t, { refs: { 'tags/nightly': commit(OTHER) } });
  assert.equal(await publishedNightly({ api: api.url, repo: 'o/r', token: 'tok' }), OTHER);
  assert.deepEqual(paths(api), ['GET /repos/o/r/git/ref/tags/nightly']);
  assert.equal(api.requests[0].headers.authorization, 'Bearer tok');
});

test('an annotated nightly tag is peeled to its commit, through a tag of a tag', async (t) => {
  const api = await fakeGitHub(t, {
    refs: { 'tags/nightly': annotated(OUTER) },
    tags: { [OUTER]: annotated(TAG), [TAG]: commit(OTHER) },
  });
  assert.equal(await publishedNightly({ api: api.url, repo: 'o/r', token: 'tok' }), OTHER);
  assert.deepEqual(paths(api), ['GET /repos/o/r/git/ref/tags/nightly', `GET /repos/o/r/git/tags/${OUTER}`, `GET /repos/o/r/git/tags/${TAG}`]);
});

test('no nightly tag is undefined', async (t) => {
  const api = await fakeGitHub(t);
  assert.equal(await publishedNightly({ api: api.url, repo: 'o/r', token: 'tok' }), undefined);
});

// --- The record --------------------------------------------------------------------------

test('the record writes and reads back, in the platforms’ order', () => {
  const platforms = { macos: record(OLDER), linux: record(HEAD) };
  const text = manifestText(platforms);
  assert.equal(
    text,
    `{\n  "linux": {\n    "sha": "${HEAD}",\n    "version": "0.1.0+nightly.202607110507.gba09dc9",\n    "date": "20260711"\n  },\n` +
      `  "macos": {\n    "sha": "${OLDER}",\n    "version": "0.1.0+nightly.202607110507.gddddddd",\n    "date": "20260711"\n  }\n}\n`,
  );
  assert.deepEqual(parseManifest(text), { linux: record(HEAD), macos: record(OLDER) });
  assert.deepEqual(parseManifest('{}'), {});
});

test('a platform whose publish has not finished reads back incomplete, and a finished one without the mark', () => {
  const unfinished = { ...record(HEAD), incomplete: true };
  const text = manifestText({ linux: unfinished, windows: record(OLDER) });
  assert.match(text, /"date": "20260711",\n {4}"incomplete": true\n/);
  assert.deepEqual(parseManifest(text), { linux: unfinished, windows: record(OLDER) });
  assert.deepEqual(parseManifest(JSON.stringify({ linux: { ...record(HEAD), incomplete: false } })), { linux: record(HEAD) });
});

test('a record that is not what the publish job writes is refused', () => {
  for (const [text, message] of [
    ['not json', /^Error: nightly-platforms\.json is not JSON \(/],
    ['[]', /^Error: nightly-platforms\.json holds no object$/],
    ['null', /^Error: nightly-platforms\.json holds no object$/],
    [JSON.stringify({ freebsd: record(HEAD) }), /^Error: nightly-platforms\.json names freebsd, no platform the nightly publishes$/],
    [JSON.stringify({ linux: { ...record(HEAD), sha: 'ba09dc9' } }), /^Error: nightly-platforms\.json's linux is not a commit, a version and a date: /],
    [JSON.stringify({ windows: { ...record(HEAD), version: '' } }), /windows is not a commit, a version and a date/],
    [JSON.stringify({ macos: { ...record(HEAD), date: '2026-07-11' } }), /macos is not a commit, a version and a date/],
    [JSON.stringify({ linux: null }), /linux is not a commit, a version and a date: null$/],
    [JSON.stringify({ linux: { ...record(HEAD), incomplete: 'yes' } }), /linux is not a commit, a version and a date/],
  ]) {
    assert.throws(() => parseManifest(text), message, text);
  }
});

test('a release without a record has each platform whose packages name the tag’s commit at that commit', () => {
  const assets = [...packages('c0ffee1'), { name: 'SHA256SUMS.txt' }];
  const version = '0.1.0+nightly.202612231209.gc0ffee1';
  const at = { sha: OTHER, version, date: '20261223' };
  assert.deepEqual(recordFromTag(OTHER, assets), { linux: at, windows: at, macos: at });
  // A platform whose packages name another commit, or that has none, is not.
  const mixed = [...packages('c0ffee1').slice(0, 2), ...packages('dddddddd').slice(2)];
  assert.deepEqual(recordFromTag(OTHER, mixed), { linux: at });
  assert.deepEqual(recordFromTag(OTHER, []), {});
  // The rpms alone carry no version in their names' form.
  assert.deepEqual(recordFromTag(OTHER, packages('c0ffee1').slice(0, 1)), {});
});

test('the release, every page of its assets, and the record it holds', async (t) => {
  const platforms = { linux: record(OTHER), windows: record(OLDER) };
  const api = await fakeGitHub(t, { assets: recorded(platforms), perPage: 2 });
  const nightly = await readNightly({ api: api.url, repo: 'o/r', token: 'tok' });
  assert.equal(nightly.release.id, 1);
  assert.equal(nightly.assets.length, 5);
  assert.deepEqual(nightly.platforms, platforms);
  const download = api.requests.find((r) => r.url === '/repos/o/r/releases/assets/104');
  assert.equal(download.headers.authorization, 'Bearer tok');
  // The tag is not read when the record is there.
  assert.equal(paths(api).some((p) => p.includes('/git/')), false);
});

test('no release and no tag is no platform published', async (t) => {
  const api = await fakeGitHub(t);
  assert.deepEqual(await readNightly({ api: api.url, repo: 'o/r', token: 'tok' }), { release: undefined, assets: [], platforms: {} });
});

// --- The plan --------------------------------------------------------------------------

test('a record with every platform at the checked-out commit skips, and reads no version', async (t) => {
  const at = record(HEAD);
  const api = await fakeGitHub(t, { assets: recorded({ linux: at, windows: at, macos: at }) });
  const { value, stdout } = await planWith(api, { cargoToml: '' });
  assert.deepEqual(value, { skip: 'true', sha: HEAD, build_linux: 'false', build_windows: 'false', build_macos: 'false' });
  assert.equal(
    stdout,
    `linux: published at ${HEAD}; up to date.\nwindows: published at ${HEAD}; up to date.\nmacos: published at ${HEAD}; up to date.\n` +
      `Every platform is published at ${HEAD}; nothing to do.\n`,
  );
});

test('a platform the record has at the checked-out commit but incomplete builds again', async (t) => {
  const at = record(HEAD);
  const api = await fakeGitHub(t, { assets: recorded({ linux: { ...at, incomplete: true }, windows: at, macos: at }) });
  const { value, stdout } = await planWith(api);
  assert.deepEqual([value.skip, value.build_linux, value.build_windows, value.build_macos], ['false', 'true', 'false', 'false']);
  assert.match(stdout, new RegExp(`^linux: published at ${HEAD}, not finished; building ${HEAD}\\.\n`));
});

test('a platform the record has at another commit, or lacks, builds, and the others do not', async (t) => {
  const api = await fakeGitHub(t, { assets: recorded({ linux: record(HEAD), windows: record(OLDER) }) });
  const { value, stdout } = await planWith(api);
  assert.deepEqual(value, {
    skip: 'false',
    sha: HEAD,
    date: '20260712',
    nightly_version: '0.1.0+nightly.202607120507.gba09dc9',
    build_linux: 'false',
    build_windows: 'true',
    build_macos: 'true',
  });
  assert.equal(
    stdout,
    `linux: published at ${HEAD}; up to date.\nwindows: published at ${OLDER}; building ${HEAD}.\nmacos: not published; building ${HEAD}.\n` +
      'Nightly version: 0.1.0+nightly.202607120507.gba09dc9\n',
  );
});

test('a release without a record and a tag on the checked-out commit skips, as before the record', async (t) => {
  const api = await fakeGitHub(t, { refs: { 'tags/nightly': commit(HEAD) }, assets: packages('ba09dc9') });
  assert.equal((await planWith(api)).value.skip, 'true');
});

test('an annotated tag on the checked-out commit stands for a release without a record', async (t) => {
  const api = await fakeGitHub(t, { refs: { 'tags/nightly': annotated(TAG) }, tags: { [TAG]: commit(HEAD) }, assets: packages('ba09dc9') });
  assert.equal((await planWith(api)).value.skip, 'true');
});

test('a release without a record and a tag on another commit builds every platform', async (t) => {
  const api = await fakeGitHub(t, { refs: { 'tags/nightly': commit(OTHER) }, assets: packages('c0ffee1') });
  const { value } = await planWith(api);
  assert.deepEqual(
    [value.skip, value.build_linux, value.build_windows, value.build_macos, value.nightly_version],
    ['false', 'true', 'true', 'true', '0.1.0+nightly.202607120507.gba09dc9'],
  );
});

test('no release and no tag builds every platform, as the first nightly', async (t) => {
  const api = await fakeGitHub(t);
  const { value, stdout } = await planWith(api);
  assert.deepEqual([value.skip, value.build_linux, value.build_windows, value.build_macos], ['false', 'true', 'true', 'true']);
  assert.match(stdout, /^linux: not published; building \w+\.\n/);
});

test('a release that cannot be read fails, rather than build or skip', async (t) => {
  const api = await fakeGitHub(t, { status: 401 });
  await assert.rejects(planWith(api), /^Error: Reading the nightly release failed \(GitHub answered: .*Bad credentials/);
});

test('a record that cannot be read fails, rather than build or skip', async (t) => {
  const api = await fakeGitHub(t, { assets: [{ name: MANIFEST, body: '{"linux": {}}' }] });
  await assert.rejects(planWith(api), /^Error: nightly-platforms\.json's linux is not a commit, a version and a date/);
});

test('a version that cannot be read fails the build', async (t) => {
  const api = await fakeGitHub(t, { assets: recorded({ linux: record(OLDER) }) });
  await assert.rejects(planWith(api, { cargoToml: '[workspace]\n' }), /could not read the workspace version/);
});
