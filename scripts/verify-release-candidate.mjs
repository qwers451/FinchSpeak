import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { readFile, lstat } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const stableVersion = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const sha256 = /^[a-f0-9]{64}$/;
const commit = /^[a-f0-9]{40}$/;
const checksumName = 'SHA256SUMS.txt';
const sourceName = 'source-commit.txt';
const repositoryRoot = new URL('../', import.meta.url);

const readJson = async (path) => JSON.parse(await readFile(path, 'utf8'));

export async function versionForRef({ GITHUB_REF_TYPE, GITHUB_REF_NAME }, root = repositoryRoot) {
  const cargo = await readFile(new URL('Cargo.toml', root), 'utf8');
  const workspacePackage = cargo.match(/^\[workspace\.package\][^\S\n]*\n([^\[]*)/m)?.[1];
  const version = workspacePackage?.match(/^version = "([^"]+)"\r?$/m)?.[1];
  assert(stableVersion.test(version), 'Workspace version must be a stable semantic version');
  const cargoLock = await readFile(new URL('Cargo.lock', root), 'utf8');
  const finchVersions = [...cargoLock.matchAll(/^name = "finch-[^"]+"\r?\nversion = "([^"]+)"/gm)];
  assert(finchVersions.length > 0, 'Cargo.lock must include Finch packages');
  const tauri = await readJson(new URL('app/tauri.conf.json', root));
  const frontend = await readJson(new URL('app/frontend/package.json', root));
  const frontendLock = await readJson(new URL('app/frontend/package-lock.json', root));
  for (const [file, observed] of [
    ['Cargo.lock', finchVersions.map(([, value]) => value)],
    ['app/tauri.conf.json', [tauri.version]],
    ['app/frontend/package.json', [frontend.version]],
    ['app/frontend/package-lock.json', [frontendLock.version, frontendLock.packages?.['']?.version]],
  ]) {
    assert(observed.every((value) => value === version), file + ' must match workspace version ' + version);
  }
  if (GITHUB_REF_TYPE === 'tag') assert.equal(GITHUB_REF_NAME, 'v' + version, 'Tag must match workspace version');
  return version;
}

async function hashFile(path) {
  assert((await lstat(path)).isFile(), path + ' must be a regular file');
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest('hex');
}

async function verifyChecksums(directory, filenames, expectedManifestHash) {
  const path = join(directory, checksumName);
  const manifestHash = await hashFile(path);
  if (expectedManifestHash !== undefined) {
    assert(sha256.test(expectedManifestHash), 'Missing or invalid checksum manifest digest from build job');
    assert.equal(manifestHash, expectedManifestHash, 'Checksum manifest differs from the verified build');
  }
  const lines = (await readFile(path, 'ascii')).trimEnd().split(/\r?\n/);
  const remaining = new Set(filenames);
  assert.equal(lines.length, remaining.size, 'Checksum manifest has the wrong number of entries');
  for (const line of lines) {
    const match = /^([a-f0-9A-F]{64})  ([a-zA-Z0-9_.-]+)$/.exec(line);
    assert(match && remaining.delete(match[2]), 'Unexpected or duplicate entry in the checksum manifest');
    const [, checksum, filename] = match;
    assert.equal(await hashFile(join(directory, filename)), checksum.toLowerCase(), filename + ' checksum mismatch');
  }
  return manifestHash;
}

async function verifySource(directory, sourceSha) {
  assert(commit.test(sourceSha), 'Missing or invalid workflow commit SHA');
  assert.equal((await readFile(join(directory, sourceName), 'ascii')).trim(), sourceSha, 'Artifact source SHA differs from workflow commit');
}

export async function verifyWindows(directory, { version, repository, sourceSha, checksumHash }) {
  const installer = 'FinchSpeak_' + version + '_x64-setup.exe';
  const publicDir = join(directory, 'public');
  await verifySource(directory, sourceSha);
  const digest = await verifyChecksums(publicDir, [
    installer, installer + '.sig', 'FinchSpeak-server-windows.zip', 'FinchSpeak-windows.zip', 'latest.json',
  ], checksumHash);
  const latest = await readJson(join(publicDir, 'latest.json'));
  assert.equal(latest.version, version, 'latest.json version differs from the tag');
  const entry = latest.platforms?.['windows-x86_64'];
  assert.equal(entry?.url, 'https://github.com/' + repository + '/releases/download/v' + version + '/' + installer,
    'latest.json does not point to this repository and release installer');
  const signature = (await readFile(join(publicDir, installer + '.sig'), 'utf8')).trim();
  assert(signature && entry.signature === signature, 'latest.json signature differs from the verified installer signature');
  for (const previous of ['1.4.1', '1.8.4', '1.9.0']) {
    const report = await readJson(join(directory, 'qa', 'upgrade-from-' + previous + '.json'));
    assert.equal(report.previous_version, previous, 'Mislabeled installer upgrade report');
    assert.equal(report.profile_storage, 'FILES_ONLY', 'Missing isolated profile file check');
    for (const result of ['fresh_install', 'upgrade', 'shortcuts', 'native_runtime', 'isolated_marker_preserved', 'uninstall']) {
      assert.equal(report[result], 'PASS', 'Installer upgrade from ' + previous + ' did not pass ' + result);
    }
  }
  return digest;
}

export async function verifyLinux(directory, { version, sourceSha, checksumHash, imageId }) {
  await verifySource(directory, sourceSha);
  assert(/^sha256:[a-f0-9]{64}$/.test(imageId), 'Missing or invalid image ID from Linux job');
  assert.equal((await readFile(join(directory, 'image-id.txt'), 'ascii')).trim(), imageId, 'Linux image ID differs from the tested image');
  await verifyChecksums(directory, ['finchspeak-server-' + version + '-linux-amd64.tar.gz'], checksumHash);
}

export async function verifyPublish(windowsDir, linuxDir, env, root) {
  assert.equal(env.GITHUB_REF_TYPE, 'tag', 'Publishing requires a tag');
  assert.equal(env.WINDOWS_RESULT, 'success', 'Windows release job must pass');
  assert.equal(env.LINUX_RESULT, 'success', 'Linux release job must pass');
  const version = await versionForRef(env, root);
  await verifyWindows(windowsDir, {
    version, repository: env.GITHUB_REPOSITORY, sourceSha: env.GITHUB_SHA, checksumHash: env.WINDOWS_CHECKSUM_HASH ?? '',
  });
  await verifyLinux(linuxDir, {
    version, sourceSha: env.GITHUB_SHA, checksumHash: env.LINUX_CHECKSUM_HASH ?? '', imageId: env.LINUX_IMAGE_ID,
  });
  return version;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [command, windowsDir, linuxDir] = process.argv.slice(2);
  const env = process.env;
  try {
    switch (command) {
      case 'version':
        console.log(await versionForRef(env));
        break;
      case 'seal-windows':
        console.log(await verifyWindows(windowsDir, {
          version: await versionForRef(env), repository: env.GITHUB_REPOSITORY, sourceSha: env.GITHUB_SHA,
        }));
        break;
      case 'publish':
        console.log(await verifyPublish(windowsDir, linuxDir, env));
        break;
      default:
        throw new Error('Expected version, seal-windows <directory>, or publish <windows-dir> <linux-dir>');
    }
  } catch (error) {
    // A failed assertion may contain values from the signature or manifests. Print only its message.
    console.error(error.message);
    process.exitCode = 1;
  }
}
