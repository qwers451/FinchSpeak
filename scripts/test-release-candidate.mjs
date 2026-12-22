import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, sep } from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { verifyPublish, versionForRef } from './verify-release-candidate.mjs';

const version = '1.8.6';
const tag = 'v' + version;
const source = 'a'.repeat(40);
const image = 'sha256:' + 'b'.repeat(64);
const repository = 'qwers451/FinchSpeak';
const installer = 'FinchSpeak_' + version + '_x64-setup.exe';
const signature = installer + '.sig';
const archive = 'finchspeak-server-' + version + '-linux-amd64.tar.gz';
const signatureFixture = new URL('../app/src/fixtures/payload.bin.sig', import.meta.url);

const digest = (data) => createHash('sha256').update(data).digest('hex');
const writeJson = (filename, object) => writeFile(filename, JSON.stringify(object));
async function checksums(dir, files) {
  const lines = await Promise.all(files.map(async (name) => digest(await readFile(join(dir, name))) + '  ' + name));
  const content = lines.join('\n') + '\n';
  await writeFile(join(dir, 'SHA256SUMS.txt'), content);
  return digest(content);
}

async function fixture(t) {
  const directory = await mkdtemp(join(tmpdir(), 'finch-release-candidate-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const root = pathToFileURL(directory + sep);
  const win = join(directory, 'release-candidate');
  const linux = join(directory, 'linux');
  const pub = join(win, 'public');
  const qa = join(win, 'qa');
  await Promise.all([pub, qa, linux, join(directory, 'app', 'frontend')].map((path) => mkdir(path, { recursive: true })));
  await writeFile(join(directory, 'Cargo.toml'), '[workspace.package]\nversion = "' + version + '"\n');
  await writeFile(join(directory, 'Cargo.lock'), '[[package]]\nname = "finch-app"\nversion = "' + version + '"\n');
  await writeJson(join(directory, 'app', 'tauri.conf.json'), { version });
  await writeJson(join(directory, 'app', 'frontend', 'package.json'), { version });
  await writeJson(join(directory, 'app', 'frontend', 'package-lock.json'), { version, packages: { '': { version } } });

  await cp(new URL('../app/src/fixtures/payload.bin', import.meta.url), join(pub, installer));
  await cp(signatureFixture, join(pub, signature));
  for (const name of ['FinchSpeak-server-windows.zip', 'FinchSpeak-windows.zip']) {
    await writeFile(join(pub, name), 'fixture ' + name);
  }
  const latest = {
    version,
    platforms: {
      'windows-x86_64': {
        signature: (await readFile(signatureFixture, 'utf8')).trim(),
        url: 'https://github.com/' + repository + '/releases/download/' + tag + '/' + installer,
      },
    },
  };
  const writeLatest = () => writeJson(join(pub, 'latest.json'), latest);
  await writeLatest();
  const windowsFiles = [installer, signature, 'FinchSpeak-server-windows.zip', 'FinchSpeak-windows.zip', 'latest.json'];
  const windowsHash = await checksums(pub, windowsFiles);
  for (const previous of ['1.4.1', '1.8.4', '1.9.0']) {
    await writeJson(join(qa, 'upgrade-from-' + previous + '.json'), {
      previous_version: previous, fresh_install: 'PASS', upgrade: 'PASS', shortcuts: 'PASS', native_runtime: 'PASS',
      isolated_marker_preserved: 'PASS', profile_storage: 'FILES_ONLY', uninstall: 'PASS',
    });
  }
  await writeFile(join(win, 'source-commit.txt'), source + '\r\n');
  await writeFile(join(linux, 'source-commit.txt'), source + '\n');
  await writeFile(join(linux, 'image-id.txt'), image + '\n');
  await writeFile(join(linux, archive), 'Linux image fixture');
  const env = {
    GITHUB_REF_TYPE: 'tag', GITHUB_REF_NAME: tag, GITHUB_REPOSITORY: repository, GITHUB_SHA: source,
    WINDOWS_RESULT: 'success', WINDOWS_CHECKSUM_HASH: windowsHash, LINUX_RESULT: 'success',
    LINUX_CHECKSUM_HASH: await checksums(linux, [archive]), LINUX_IMAGE_ID: image,
  };
  return {
    env, root, pub, linux, win, latest, writeLatest, windowsFiles,
    verify: () => verifyPublish(win, linux, env, root),
  };
}

test('the publish gate accepts both tested artifact sets and the exact release tag', async (t) => {
  const { verify } = await fixture(t);
  assert.equal(await verify(), version);
});

test('manual dispatch on a branch uses the source version and cannot publish', async (t) => {
  const { verify, env, root } = await fixture(t);
  env.GITHUB_REF_TYPE = 'branch';
  env.GITHUB_REF_NAME = 'some-branch';
  assert.equal(await versionForRef(env, root), version);
  await assert.rejects(verify, /Publishing requires a tag/);
});

test('both build results must be successful', async (t) => {
  const { verify, env } = await fixture(t);
  env.WINDOWS_RESULT = 'failure';
  await assert.rejects(verify, /Windows release job must pass/);
  env.WINDOWS_RESULT = 'success';
  env.LINUX_RESULT = 'cancelled';
  await assert.rejects(verify, /Linux release job must pass/);
});

test('mismatched and noncanonical tag names block publication', async (t) => {
  const { verify, env } = await fixture(t);
  for (const invalid of ['v1.8.4', 'vv1.8.6', 'V1.8.6']) {
    env.GITHUB_REF_NAME = invalid;
    await assert.rejects(verify, /Tag must match workspace version/);
  }
});

test('source versions must agree with the workspace version', async (t) => {
  const { verify, root } = await fixture(t);
  await writeJson(new URL('app/frontend/package.json', root), { version: '1.8.4' });
  await assert.rejects(verify, /app\/frontend\/package.json must match workspace version/);
});

test('both artifact sets must come from the triggering source commit', async (t) => {
  const { verify, win, linux } = await fixture(t);
  const wrong = 'c'.repeat(40) + '\n';
  await writeFile(join(win, 'source-commit.txt'), wrong);
  await assert.rejects(verify, /Artifact source SHA differs/);
  await writeFile(join(win, 'source-commit.txt'), source + '\n');
  await writeFile(join(linux, 'source-commit.txt'), wrong);
  await assert.rejects(verify, /Artifact source SHA differs/);
});

test('missing files and swapped installer signatures block publication', async (t) => {
  const { verify, pub } = await fixture(t);
  const filename = join(pub, signature);
  await writeFile(filename, 'different signature');
  await assert.rejects(verify, /\.sig checksum mismatch/);
  await rm(filename);
  await assert.rejects(verify, /ENOENT/);
});

test('swapping installer, signature and checksums together is detected', async (t) => {
  const { verify, pub, latest, writeLatest, windowsFiles } = await fixture(t);
  await writeFile(join(pub, installer), 'unverified installer');
  await writeFile(join(pub, signature), 'different signature');
  latest.platforms['windows-x86_64'].signature = 'different signature';
  await writeLatest();
  await checksums(pub, windowsFiles);
  await assert.rejects(verify, /Checksum manifest differs from the verified build/);
});

test('a producer checksum cannot excuse mismatched updater metadata', async (t) => {
  const { verify, pub, env, latest, writeLatest, windowsFiles } = await fixture(t);
  const entry = latest.platforms['windows-x86_64'];
  const url = entry.url;
  entry.url = url.replace(repository, 'other/repository');
  await writeLatest();
  env.WINDOWS_CHECKSUM_HASH = await checksums(pub, windowsFiles);
  await assert.rejects(verify, /latest.json does not point to this repository/);
  entry.url = url;
  entry.signature = 'different signature';
  await writeLatest();
  env.WINDOWS_CHECKSUM_HASH = await checksums(pub, windowsFiles);
  await assert.rejects(verify, /latest.json signature differs/);
  latest.version = '1.8.4';
  await writeLatest();
  env.WINDOWS_CHECKSUM_HASH = await checksums(pub, windowsFiles);
  await assert.rejects(verify, /latest.json version differs/);
});

test('Linux archive hashes and image ID must match the Linux job', async (t) => {
  const { verify, linux } = await fixture(t);
  await writeFile(join(linux, 'image-id.txt'), 'sha256:' + 'c'.repeat(64) + '\n');
  await assert.rejects(verify, /Linux image ID differs/);
  await writeFile(join(linux, 'image-id.txt'), image + '\n');
  await writeFile(join(linux, archive), 'unverified image');
  await assert.rejects(verify, /tar\.gz checksum mismatch/);
});

test('missing checksum provenance and failed migration reports block publication', async (t) => {
  const { verify, env, win } = await fixture(t);
  const hash = env.WINDOWS_CHECKSUM_HASH;
  delete env.WINDOWS_CHECKSUM_HASH;
  await assert.rejects(verify, /Missing or invalid checksum manifest digest/);
  env.WINDOWS_CHECKSUM_HASH = hash;
  const recent = join(win, 'qa', 'upgrade-from-1.9.0.json');
  const current = JSON.parse(await readFile(recent, 'utf8'));
  await writeJson(recent, { ...current, shortcuts: 'FAIL' });
  await assert.rejects(verify, /Installer upgrade from 1.9.0 did not pass shortcuts/);
  await writeJson(recent, current);
  const report = join(win, 'qa', 'upgrade-from-1.8.4.json');
  const body = JSON.parse(await readFile(report, 'utf8'));
  await writeJson(report, { ...body, upgrade: 'FAIL' });
  await assert.rejects(verify, /Installer upgrade from 1.8.4 did not pass upgrade/);
});
