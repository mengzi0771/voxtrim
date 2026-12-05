#!/usr/bin/env node
/**
 * VoxTrim 零 GPL 合规审计脚本（M4-01）
 *
 * 依据 AGENTS.md 第 5.1 节「FFmpeg 协议合规红线」与 docs/plan.md `M4-01`：
 *   1. 内置 ffmpeg 必须为纯 LGPL 构建：严禁 `--enable-gpl` / `--enable-nonfree` /
 *      `libx264` / `libx265` / `libfdk_aac` / `vidstab`；
 *   2. 必须包含 `libass`（ISC）滤镜与 `libopenh264`（BSD）编码器兜底；
 *   3. 内置 OFL 中文字体与 OFL.txt 必须存在于 `src-tauri/resources/fonts/`；
 *   4. Rust（cargo metadata）与 Node（node_modules）依赖不得存在 GPL / AGPL / SSPL 传染。
 *
 * 用法：
 *   node scripts/check_license_compliance.mjs             # 全量审计
 *   node scripts/check_license_compliance.mjs --self-test # 只跑解析器自检（不依赖二进制）
 *   node scripts/check_license_compliance.mjs --skip-cargo # 跳过 Rust 依赖扫描
 *   node scripts/check_license_compliance.mjs --strict     # 工具缺失也视为失败
 *   node scripts/check_license_compliance.mjs --ffmpeg-text-dir <dir>
 *        # 离线回归模式：从 <dir>/version.txt、codecs.txt、filters.txt 读取
 *        # 捕获的 ffmpeg 输出，不执行二进制（用于验证违规拦截与退出码）
 *
 * 退出码：0 = 全部通过；1 = 检出违规；2 = 环境/工具链错误。
 */

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const BINARIES_DIR = join(ROOT, 'src-tauri', 'binaries');
const FONTS_DIR = join(ROOT, 'src-tauri', 'resources', 'fonts');
const CARGO_MANIFEST = join(ROOT, 'src-tauri', 'Cargo.toml');

/** 禁止出现的 `--enable-*` 编译开关（统一小写、下划线归一为连字符）。 */
const FORBIDDEN_ENABLE_FLAGS = [
  '--enable-gpl',
  '--enable-nonfree',
  '--enable-libx264',
  '--enable-libx265',
  '--enable-libfdk-aac',
  '--enable-libvidstab',
];

/** 禁止出现在编解码器清单中的组件名。 */
const FORBIDDEN_CODEC_TOKENS = ['libx264', 'libx265', 'libfdk_aac'];

/** 禁止出现在滤镜清单中的组件名。 */
const FORBIDDEN_FILTER_NAMES = ['vidstabdetect', 'vidstabtransform'];

/** 传染性协议：命中且无宽松分支即判违规（LGPL 允许，故不列入）。 */
const FORBIDDEN_LICENSE_TOKENS = ['gpl', 'agpl', 'sspl'];

const violations = [];
const warnings = [];

function fail(message) {
  violations.push(message);
}

function warn(message) {
  warnings.push(message);
}

/* -------------------------------------------------------------------------- */
/* 纯解析逻辑（供 --self-test 复用，禁止在此读写磁盘）                          */
/* -------------------------------------------------------------------------- */

/** 归一化单个 `--enable-*` 开关，便于大小写与下划线差异比较。 */
function normalizeFlag(flag) {
  return flag.trim().toLowerCase().replace(/_/g, '-');
}

/** 从 `ffmpeg -version` 输出中取出 `configuration:` 行。 */
export function extractConfiguration(versionText) {
  const line = String(versionText)
    .split(/\r?\n/)
    .find((item) => item.startsWith('configuration:'));
  return line ?? '';
}

/** 检出 configuration 行中被显式 `--enable-` 的 GPL 组件。 */
export function findForbiddenEnableFlags(versionText) {
  const config = extractConfiguration(versionText);
  if (config === '') {
    return [];
  }
  const tokens = config.split(/\s+/).map(normalizeFlag);
  return FORBIDDEN_ENABLE_FLAGS.filter((flag) => tokens.includes(normalizeFlag(flag)));
}

/** 剔除 `-codecs` / `-filters` 输出里的版本与 configuration 噪声行。 */
export function stripHeaderLines(text) {
  return String(text)
    .split(/\r?\n/)
    .filter((line) => {
      const trimmed = line.trim();
      return (
        trimmed !== '' &&
        !trimmed.startsWith('configuration:') &&
        !trimmed.startsWith('ffmpeg version') &&
        !trimmed.startsWith('built with') &&
        !trimmed.startsWith('lib')
      );
    });
}

/** 检出编解码器清单中残留的 GPL 组件。 */
export function findForbiddenCodecTokens(codecsText) {
  const found = new Set();
  for (const line of stripHeaderLines(codecsText)) {
    const lower = line.toLowerCase();
    for (const token of FORBIDDEN_CODEC_TOKENS) {
      if (new RegExp(`\\b${token}\\b`).test(lower)) {
        found.add(token);
      }
    }
  }
  return [...found];
}

/** 检出滤镜清单中残留的 vidstab 组件。 */
export function findForbiddenFilterNames(filtersText) {
  const found = [];
  for (const line of stripHeaderLines(filtersText)) {
    const columns = line.trim().split(/\s+/);
    const name = columns[1] ?? '';
    if (FORBIDDEN_FILTER_NAMES.includes(name.toLowerCase())) {
      found.push(name);
    }
  }
  return found;
}

/** 滤镜清单中是否包含指定滤镜名。 */
export function hasFilter(filtersText, name) {
  return stripHeaderLines(filtersText).some((line) => {
    const columns = line.trim().split(/\s+/);
    return columns[1] === name;
  });
}

/** 汇总 `-codecs` 输出里所有 `(encoders: ...)` 声明的编码器名。 */
export function collectEncoderNames(codecsText) {
  const names = new Set();
  for (const line of stripHeaderLines(codecsText)) {
    const match = /\(encoders:([^)]*)\)/.exec(line);
    if (match === null) {
      continue;
    }
    for (const name of match[1].trim().split(/\s+/)) {
      if (name !== '') {
        names.add(name);
      }
    }
  }
  return names;
}

/** 拆出 SPDX 表达式中的 OR 分支。 */
export function licenseBranches(expression) {
  return String(expression)
    .split(/\s+OR\s+/i)
    .map((branch) => branch.trim())
    .filter((branch) => branch !== '');
}

/** 单个分支是否命中传染性协议（`LGPL-2.1` 不算，因其以 `LGPL` 开头）。 */
export function branchIsForbidden(branch) {
  const tokens = branch
    .toUpperCase()
    .split(/[^A-Z0-9]+/)
    .filter((token) => token !== '');
  return tokens.some((token) => FORBIDDEN_LICENSE_TOKENS.includes(token.toLowerCase()));
}

/** 协议表达式是否整体违规：所有 OR 分支都命中传染性协议时才算。 */
export function licenseIsForbidden(expression) {
  if (typeof expression !== 'string' || expression.trim() === '') {
    return false;
  }
  const branches = licenseBranches(expression);
  if (branches.length === 0) {
    return false;
  }
  return branches.every((branch) => branchIsForbidden(branch));
}

/* -------------------------------------------------------------------------- */
/* 环境探测                                                                    */
/* -------------------------------------------------------------------------- */

function targetTriple() {
  const { platform, arch } = process;
  if (platform === 'win32') {
    return arch === 'arm64' ? 'aarch64-pc-windows-msvc' : 'x86_64-pc-windows-msvc';
  }
  if (platform === 'darwin') {
    return arch === 'arm64' ? 'aarch64-apple-darwin' : 'x86_64-apple-darwin';
  }
  if (platform === 'linux') {
    return arch === 'arm64' ? 'aarch64-unknown-linux-gnu' : 'x86_64-unknown-linux-gnu';
  }
  return `${arch}-unknown-${platform}`;
}

function binaryCandidates(name) {
  const ext = process.platform === 'win32' ? '.exe' : '';
  return [join(BINARIES_DIR, `${name}-${targetTriple()}${ext}`), join(BINARIES_DIR, `${name}${ext}`)];
}

function resolveBinary(name) {
  const candidates = binaryCandidates(name);
  const hit = candidates.find((candidate) => existsSync(candidate));
  return hit ?? null;
}

function runBinary(binary, args) {
  const result = execFileSync(binary, args, {
    encoding: 'utf8',
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  return result ?? '';
}

function runBinaryLenient(binary, args) {
  try {
    return runBinary(binary, args);
  } catch (error) {
    const stdout = typeof error?.stdout === 'string' ? error.stdout : '';
    const stderr = typeof error?.stderr === 'string' ? error.stderr : '';
    if (stdout !== '' || stderr !== '') {
      return `${stdout}${stderr}`;
    }
    throw error;
  }
}

/* -------------------------------------------------------------------------- */
/* 审计项                                                                      */
/* -------------------------------------------------------------------------- */

function auditFfmpegBinaries(ffmpegTextDir) {
  let versionText;
  let codecsText;
  let filtersText;

  if (ffmpegTextDir !== null) {
    const readFixture = (name) => {
      const path = join(ffmpegTextDir, name);
      if (!existsSync(path)) {
        fail(`离线回归模式缺少输出捕获文件：${path}`);
        return '';
      }
      return readFileSync(path, 'utf8');
    };
    versionText = readFixture('version.txt');
    codecsText = readFixture('codecs.txt');
    filtersText = readFixture('filters.txt');
    console.log(`  离线回归模式：读取 ${ffmpegTextDir}`);
  } else {
    const ffmpeg = resolveBinary('ffmpeg');
    const ffprobe = resolveBinary('ffprobe');

    if (ffmpeg === null) {
      fail(`未找到内置 ffmpeg（期望路径：${binaryCandidates('ffmpeg')[0]}）`);
      return;
    }
    if (ffprobe === null) {
      fail(`未找到内置 ffprobe（期望路径：${binaryCandidates('ffprobe')[0]}）`);
    }

    versionText = runBinaryLenient(ffmpeg, ['-version']);
    codecsText = runBinaryLenient(ffmpeg, ['-codecs']);
    filtersText = runBinaryLenient(ffmpeg, ['-filters']);
  }

  const config = extractConfiguration(versionText);
  if (config === '') {
    fail('无法从 ffmpeg -version 输出解析 configuration 行，合规状态不可判定');
  } else {
    console.log(`  ffmpeg 构建配置：${config.replace(/^configuration:\s*/, '').slice(0, 160)}…`);
  }

  for (const flag of findForbiddenEnableFlags(versionText)) {
    fail(`ffmpeg 编译配置包含 GPL 开关：${flag}`);
  }

  for (const token of findForbiddenCodecTokens(codecsText)) {
    fail(`ffmpeg 编解码器清单残留 GPL 组件：${token}`);
  }

  for (const name of findForbiddenFilterNames(filtersText)) {
    fail(`ffmpeg 滤镜清单残留 GPL 组件：${name}`);
  }

  if (!hasFilter(filtersText, 'ass')) {
    fail('ffmpeg 缺少 libass 的 `ass` 滤镜，无法完成硬字幕烧录');
  }

  const encoders = collectEncoderNames(codecsText);
  if (!encoders.has('libopenh264')) {
    fail('ffmpeg 缺少 `libopenh264` 软编兜底编码器');
  }

  const platformEncoder = process.platform === 'darwin' ? 'h264_videotoolbox' : 'h264_mf';
  if (!encoders.has(platformEncoder)) {
    warn(`当前平台未探测到硬件编码器 ${platformEncoder}，运行时将走 libopenh264 软编兜底`);
  }
}

function auditFonts() {
  if (!existsSync(FONTS_DIR)) {
    fail(`未找到内置字体目录：${FONTS_DIR}`);
    return;
  }

  const entries = readdirSync(FONTS_DIR);
  const fontFiles = entries.filter((name) => /\.(otf|ttf|ttc)$/i.test(name));
  if (fontFiles.length === 0) {
    fail('内置字体目录下缺少 OFL 中文字体文件（*.otf / *.ttf / *.ttc）');
  } else {
    console.log(`  内置字体：${fontFiles.join('、')}`);
  }

  const oflText = entries.find((name) => /^ofl(\.txt)?$/i.test(name));
  if (oflText === undefined) {
    fail('内置字体目录缺少 OFL.txt 协议声明文件');
    return;
  }

  const oflBody = readFileSync(join(FONTS_DIR, oflText), 'utf8');
  if (!/SIL OPEN FONT LICENSE/i.test(oflBody)) {
    fail(`${oflText} 内容不包含 SIL Open Font License 正文`);
  }
}

function findCargo() {
  const ext = process.platform === 'win32' ? '.exe' : '';
  const candidates = ['cargo', join(homedir(), '.cargo', 'bin', `cargo${ext}`)];
  for (const candidate of candidates) {
    try {
      execFileSync(candidate, ['--version'], {
        encoding: 'utf8',
        timeout: 20_000,
        windowsHide: true,
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      return candidate;
    } catch {
      continue;
    }
  }
  return null;
}

function auditCargoLicenses(strict) {
  const cargo = findCargo();
  if (cargo === null) {
    if (strict) {
      fail('未找到 cargo，无法审计 Rust 依赖协议');
    } else {
      warn('未找到 cargo，已跳过 Rust 依赖协议扫描（加 --strict 可视为失败）');
    }
    return;
  }

  let metadata;
  try {
    const raw = execFileSync(cargo, ['metadata', '--format-version', '1', '--manifest-path', CARGO_MANIFEST, '--offline'], {
      encoding: 'utf8',
      timeout: 180_000,
      maxBuffer: 256 * 1024 * 1024,
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    metadata = JSON.parse(raw);
  } catch (error) {
    const reason = error instanceof Error ? error.message.split('\n')[0] : String(error);
    if (strict) {
      fail(`cargo metadata 执行失败，无法审计 Rust 依赖协议：${reason}`);
    } else {
      warn(`cargo metadata 执行失败，已跳过 Rust 依赖协议扫描：${reason}`);
    }
    return;
  }

  const packages = Array.isArray(metadata?.packages) ? metadata.packages : [];
  let scanned = 0;
  let unlicensed = 0;

  for (const pkg of packages) {
    const label = `${pkg?.name ?? '<unknown>'}@${pkg?.version ?? '<unknown>'}`;
    const license = typeof pkg?.license === 'string' ? pkg.license : '';
    if (license.trim() === '') {
      unlicensed += 1;
      warn(`Rust 依赖缺少协议字段，需人工复核：${label}`);
      continue;
    }
    scanned += 1;
    if (licenseIsForbidden(license)) {
      fail(`Rust 依赖存在传染性协议：${label} → ${license}`);
    }
  }

  console.log(`  Rust 依赖：共 ${packages.length} 个，已判定协议 ${scanned} 个，缺失协议 ${unlicensed} 个`);
}

function auditNodeLicenses() {
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8'));
  } catch (error) {
    fail(`读取 package.json 失败：${error instanceof Error ? error.message : String(error)}`);
    return;
  }

  const deps = {
    ...(manifest?.dependencies ?? {}),
    ...(manifest?.devDependencies ?? {}),
  };
  const names = Object.keys(deps);
  let scanned = 0;
  let missing = 0;

  for (const name of names) {
    const pkgPath = join(ROOT, 'node_modules', ...name.split('/'), 'package.json');
    if (!existsSync(pkgPath) || !statSync(pkgPath).isFile()) {
      missing += 1;
      warn(`node_modules 中缺少依赖 ${name}，请先执行 pnpm install 后重跑`);
      continue;
    }

    let license = '';
    try {
      const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
      license = typeof pkg?.license === 'string' ? pkg.license : '';
      if (license === '' && Array.isArray(pkg?.licenses)) {
        license = pkg.licenses
          .map((item) => (typeof item === 'string' ? item : item?.type))
          .filter((item) => typeof item === 'string')
          .join(' OR ');
      }
    } catch {
      warn(`解析 ${name}/package.json 失败，已跳过`);
      continue;
    }

    if (license.trim() === '') {
      warn(`Node 依赖缺少协议字段，需人工复核：${name}`);
      continue;
    }

    scanned += 1;
    if (licenseIsForbidden(license)) {
      fail(`Node 依赖存在传染性协议：${name} → ${license}`);
    }
  }

  console.log(`  Node 依赖：共 ${names.length} 个，已判定协议 ${scanned} 个，未安装 ${missing} 个`);
}

/* -------------------------------------------------------------------------- */
/* 自检                                                                        */
/* -------------------------------------------------------------------------- */

function runSelfTest() {
  const cases = [];
  const check = (label, actual, expected) => {
    const ok = JSON.stringify(actual) === JSON.stringify(expected);
    cases.push({ label, ok, actual, expected });
  };

  const cleanVersion = [
    'ffmpeg version n9.1 Copyright (c) 2000-2026 the FFmpeg developers',
    'configuration: --enable-version3 --enable-libass --enable-libopenh264 --disable-libx264 --disable-libx265 --disable-libfdk-aac --disable-libvidstab',
  ].join('\n');
  check('纯 LGPL 配置应放行', findForbiddenEnableFlags(cleanVersion), []);

  const gplVersion = cleanVersion.replace('--enable-version3', '--enable-gpl --enable-version3');
  check('--enable-gpl 应拦截', findForbiddenEnableFlags(gplVersion), ['--enable-gpl']);

  const nonfreeVersion = `${cleanVersion} --enable-nonfree`;
  check('--enable-nonfree 应拦截', findForbiddenEnableFlags(nonfreeVersion), ['--enable-nonfree']);

  const x264Version = `${cleanVersion} --enable-libx264`;
  check('--enable-libx264 应拦截', findForbiddenEnableFlags(x264Version), ['--enable-libx264']);

  const cleanCodecs = [
    'configuration: --enable-libopenh264',
    ' DEV.LS h264  H.264 (decoders: h264 libopenh264) (encoders: libopenh264 h264_mf)',
  ].join('\n');
  check('configuration 行不得误报 libx264', findForbiddenCodecTokens(cleanCodecs), []);

  const dirtyCodecs = ' DEV.LS h264  H.264 (decoders: h264 libx264) (encoders: libx264)';
  check('编解码器残留 libx264 应拦截', findForbiddenCodecTokens(dirtyCodecs), ['libx264']);

  const cleanFilters = ' .. ass               V->V       Render ASS subtitles onto input video';
  check('ass 滤镜应识别', hasFilter(cleanFilters, 'ass'), true);
  check('缺失 ass 滤镜应判定为 false', hasFilter(' .. subtitles V->V Render text', 'ass'), false);

  const dirtyFilters = ' .. vidstabdetect     V->V       Extract relative transformations';
  check('vidstabdetect 滤镜应拦截', findForbiddenFilterNames(dirtyFilters), ['vidstabdetect']);

  const encoders = collectEncoderNames(' DEV.LS h264  H.264 (encoders: libopenh264 h264_mf)');
  check('编码器清单应包含 libopenh264', encoders.has('libopenh264'), true);
  check('编码器清单应包含 h264_mf', encoders.has('h264_mf'), true);

  check('纯 GPL-3.0 应判违规', licenseIsForbidden('GPL-3.0-only'), true);
  check('AGPL 应判违规', licenseIsForbidden('AGPL-3.0'), true);
  check('MIT 应放行', licenseIsForbidden('MIT'), false);
  check('MIT OR GPL-3.0 应放行（存在宽松分支）', licenseIsForbidden('MIT OR GPL-3.0-only'), false);
  check('LGPL-2.1 应放行', licenseIsForbidden('LGPL-2.1-or-later'), false);
  check('MIT OR Apache-2.0 OR LGPL-2.1 应放行', licenseIsForbidden('MIT OR Apache-2.0 OR LGPL-2.1-or-later'), false);

  const failed = cases.filter((item) => !item.ok);
  for (const item of cases) {
    console.log(`  ${item.ok ? '✓' : '✗'} ${item.label}`);
    if (!item.ok) {
      console.log(`      actual   = ${JSON.stringify(item.actual)}`);
      console.log(`      expected = ${JSON.stringify(item.expected)}`);
    }
  }

  console.log('');
  if (failed.length > 0) {
    console.error(`自检失败：${failed.length} / ${cases.length} 项未通过`);
    process.exit(1);
  }
  console.log(`自检通过：${cases.length} / ${cases.length} 项`);
  process.exit(0);
}

/* -------------------------------------------------------------------------- */
/* 入口                                                                        */
/* -------------------------------------------------------------------------- */

function main() {
  const argv = process.argv.slice(2);
  if (argv.includes('--self-test')) {
    runSelfTest();
    return;
  }

  const strict = argv.includes('--strict');
  const skipCargo = argv.includes('--skip-cargo');

  const textDirIndex = argv.indexOf('--ffmpeg-text-dir');
  let ffmpegTextDir = null;
  if (textDirIndex >= 0) {
    const value = argv[textDirIndex + 1];
    if (value === undefined || value.startsWith('--')) {
      console.error('--ffmpeg-text-dir 需要指定目录参数');
      process.exit(2);
    }
    ffmpegTextDir = resolve(value);
  }

  console.log('VoxTrim 零 GPL 合规审计（M4-01）');
  console.log(`仓库根目录：${ROOT}`);
  console.log(`目标三元组：${targetTriple()}`);
  console.log('');

  console.log('[1/4] 内置 FFmpeg 协议与组件清单');
  auditFfmpegBinaries(ffmpegTextDir);

  console.log('[2/4] 内置 OFL 中文字体');
  auditFonts();

  console.log('[3/4] Rust 依赖协议');
  if (skipCargo) {
    console.log('  已按 --skip-cargo 跳过');
  } else {
    auditCargoLicenses(strict);
  }

  console.log('[4/4] Node 依赖协议');
  auditNodeLicenses();

  console.log('');
  if (warnings.length > 0) {
    console.log(`提示（${warnings.length} 条，不阻断）：`);
    for (const message of warnings) {
      console.log(`  · ${message}`);
    }
    console.log('');
  }

  if (violations.length > 0) {
    console.error(`合规审计失败：检出 ${violations.length} 项违规`);
    for (const message of violations) {
      console.error(`  ✗ ${message}`);
    }
    process.exit(1);
  }

  console.log('合规审计通过：零 GPL 传染，LGPL FFmpeg + libass + libopenh264 + OFL 字体齐备');
  process.exit(0);
}

main();
