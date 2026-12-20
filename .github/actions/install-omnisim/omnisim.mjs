// OmniSim, the ASCOM Alpaca simulators the BDD suites spawn: which release
// asset each runner takes, and its install, into <workspace>/omnisim on a
// runner or into a directory a developer names.
//
// The SHA-256 values are pinned against the OmniSim release assets named
// below. They point at the patched fork ivonnyssen/ASCOM.Alpaca.Simulators
// (REPO), tag v0.5.0-467.5 = v0.5.0-326.4 + --multi-instance +
// OMNISIM_SETTINGS_DIR, with --multi-instance also skipping the Windows
// tray icon, + a lock on the camera's cooler + a DestinationSideOfPier
// that reads the sidereal time its slews do.
//
// The 467.x series gives every test process a private OmniSim, which is
// what lets the OmniSim BDD suites run in parallel and rp:bdd shard.
// 467.1 adds `--multi-instance` (skips upstream's machine-global
// single-instance guard: named Mutex + named-pipe command server);
// 467.2 adds the OMNISIM_SETTINGS_DIR env var (re-roots the profile
// store — the default location is not redirectable on Windows or macOS,
// where concurrent instances otherwise share one store and leak
// persisted settings across suites); 467.3 makes --multi-instance skip
// the Windows tray icon too, whose identity (a hash of the binary's
// path) is as machine-global as the mutex: instances starting together
// fight over it, and the loser dies of an unhandled .NET exception (exit
// code 0xe0434352) before it serves anything. bdd-infra ALWAYS passes
// both, so this pin is a hard floor: an older binary exits at startup
// whenever another instance is running, silently shares the profile
// store, or crashes on the icon. 467.4 holds one lock across the camera's
// cooler-timer ticks and its cooler properties: without it a tick can
// leave a camera whose cooler was just switched off reading CoolerPower
// 100, and rp's cooler scenarios read it as still running. 467.5 takes
// DestinationSideOfPier's hour angle from the tick-cached SiderealTime a
// slew's target is computed from, not the live clock: without it, for
// one tick after a target crosses the meridian, the driver predicts pier
// East for a slew that stays on pier West, and rp's meridian flip fails.
//
// The carried 326.x series fixes races in TelescopeHardware's slew
// engine; on upstream's build they hang rp's park poll and wedge
// center_on_target on IsSlewing. 326.1 locks the slew-engine writers and
// the IsSlewing/RA/Dec readers; 326.2 the AtPark/SlewState readers;
// 326.3 disposes the prior slew timer on Init() and resets the slew
// state under hardwareLock; 326.4 closes the IsSlewing wedge.
// ConformU-clean against upstream.
//
// Moving to upstream (REPO = ASCOMInitiative/ASCOM.Alpaca.Simulators,
// VERSION = v0.5.0) is more than a SHA refresh: upstream has no
// --multi-instance, so the bdd-infra spawn path would have to change
// too. Moving REPO or VERSION requires refreshing the SHAs — the download
// fails closed on any mismatch.

import { existsSync } from 'node:fs';
import { rename, rm } from 'node:fs/promises';
import path from 'node:path';

import { addPath, exportVariable, io, warning } from '../lib/helpers.mjs';
import {
  cacheKey,
  checkReplaceable,
  download,
  forRunner,
  makeRunnable,
  markInstalled,
  onlyDirectory,
  unpack,
  withWorkDir,
} from '../lib/install.mjs';

/** The GitHub repo, and its release, whose assets ASSETS pins. */
export const REPO = 'ivonnyssen/ASCOM.Alpaca.Simulators';
export const VERSION = 'v0.5.0-467.5';

/** Each runner's release asset and its SHA-256. */
export const ASSETS = {
  'Linux-X64': {
    name: 'ascom.alpaca.simulators.linux-x64.tar.xz',
    sha256: '0b483572bd637154cb22cad0990653f6dc8995a250746e41afe6f9d97c688f34',
  },
  'Linux-ARM64': {
    name: 'ascom.alpaca.simulators.linux-aarch64.tar.xz',
    sha256: '26c3d467f17e74b66719a71b95a584d31e8410905a6d9306e2d3db3a09e9cfa6',
  },
  'macOS-ARM64': {
    name: 'ascom.alpaca.simulators.macos-arm64.zip',
    sha256: '371b41c29f5982b201727ba7fbecc7c8f93f36bb6da46806a557066f42dea89a',
  },
  'macOS-X64': {
    name: 'ascom.alpaca.simulators.macos-x64.zip',
    sha256: '3aabfdcb2333df99da87e87671a233977a74e75e8c48bf7ba84fa68e67a36553',
  },
  'Windows-X64': {
    name: 'ascom.alpaca.simulators.windows-x64.zip',
    sha256: '6c6ce7d44fcd6a8216c77d68f86b4a9ee665311457492461b46604c2a898344a',
  },
};

/**
 * What `runner` installs: the asset ({ name, url, pin }), the binary's file
 * name, and the cache key.
 */
export function resolve({ runner, server = 'https://github.com' }) {
  const { name, sha256 } = forRunner(ASSETS, runner, 'OmniSim');
  const asset = { name, url: `${server}/${REPO}/releases/download/${VERSION}/${name}`, pin: { sha256 } };
  return {
    asset,
    binary: runner.startsWith('Windows-') ? 'ascom.alpaca.simulators.exe' : 'ascom.alpaca.simulators',
    key: cacheKey(`omnisim-${VERSION}`, [asset]),
  };
}

// Downloads, checks and unpacks the release into `dir`, replacing what is
// there. The release archive holds one directory, which becomes `dir`.
async function unpackInto({ asset, binary, dir, download: options }) {
  await withWorkDir(dir, async (work) => {
    const archive = path.join(work, asset.name);
    await download(asset, archive, options);
    const unpacked = path.join(work, 'unpacked');
    await unpack(archive, unpacked);
    const top = await onlyDirectory(unpacked);
    if (!existsSync(path.join(top, binary))) {
      throw new Error(`${asset.name} holds no ${binary} in ${path.basename(top)}`);
    }
    await rm(dir, { recursive: true, force: true });
    await rename(top, dir);
  });
}

/**
 * Installs OmniSim into `<workspace>/omnisim`, unless `cached` says the cache
 * restored it there, then puts that directory on PATH and exports
 * OMNISIM_PATH, the binary's path.
 */
export async function install({ asset, binary, workspace, cached, download: options }) {
  const dir = path.join(workspace, 'omnisim');
  if (cached && existsSync(path.join(dir, binary))) {
    io.stdout(`OmniSim restored from the cache into ${dir}\n`);
  } else {
    if (cached) warning(`The cache restored ${dir} without ${binary}; downloading OmniSim again`);
    await unpackInto({ asset, binary, dir, download: options });
  }
  await makeRunnable(dir, binary);
  // `${workspace}/omnisim/...`, joined with '/' on Windows too: Bazel
  // forwards OMNISIM_PATH into its tests (.bazelrc), so the string is part of
  // every BDD test's cache key, and a new spelling of the same path would miss
  // every one of them once.
  addPath(`${workspace}/omnisim`);
  exportVariable('OMNISIM_PATH', `${workspace}/omnisim/${binary}`);
}

/**
 * A developer's install of what `resolve` chose into `dir`, which it replaces
 * only when it is empty or an earlier install marked it. Resolves to the
 * variables that point the BDD suites at it.
 */
export async function installAt(dir, { asset, binary }, { download: options } = {}) {
  await checkReplaceable(dir);
  await unpackInto({ asset, binary, dir, download: options });
  await markInstalled(dir, `OmniSim ${VERSION}, ${asset.name}`);
  await makeRunnable(dir, binary);
  return { OMNISIM_PATH: path.join(dir, binary) };
}
