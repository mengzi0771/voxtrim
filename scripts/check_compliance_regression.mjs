#!/usr/bin/env node
/**
 * VoxTrim 零 GPL 合规门禁的「反向用例」回归脚本（M4-01 · T2）。
 *
 * 目的：把已经真实触发过的六条违规判据固化为可重复执行的命令，防止
 * `scripts/check_license_compliance.mjs` 后续被改动成「恒真门禁」。
 *
 * 做法：完全离线。脚本在系统临时目录下生成 dirty / clean 两组
 * `version.txt` / `codecs.txt` / `filters.txt` 夹具，再以
 * `--skip-cargo --ffmpeg-text-dir <dir>` 调用门禁本体：
 *   - dirty 夹具必须被拦截（退出码 1，且六条违规原文全部出现）；
 *   - clean 夹具必须放行（退出码 0，且打印通过结语）。
 *
 * 不依赖 Rust 工具链、不依赖 `src-tauri/binaries/`、不执行任何外部二进制。
 *
 * 用法：
 *   node scripts/check_compliance_regression.mjs
 */

import { execFileSync } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const SCRIPT = join(ROOT, 'scripts', 'check_license_compliance.mjs');

// 首选系统临时目录：仓库 `tmp/` 下曾出现无法读写的残留目录，绕开以免误判。
const WORK = join(tmpdir(), `voxtrim-compliance-regression-${process.pid}`);
const FALLBACK_WORK = join(ROOT, 'tmp', `compliance-regression-${process.pid}`);

/* -------------------------------------------------------------------------- */
/* 夹具                                                                        */
/* -------------------------------------------------------------------------- */

const DIRTY_FIXTURES = {
  'version.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-gpl --enable-libx264 --enable-libass --disable-libopenh264',
  ].join('\n'),
  'codecs.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-gpl --enable-libx264',
    ' DEV.LS h264  H.264 (decoders: h264) (encoders: libx264 libx265)',
  ].join('\n'),
  'filters.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-gpl --enable-libx264',
    ' .. vidstabdetect     V->V       Extract relative transformations',
  ].join('\n'),
};

const CLEAN_FIXTURES = {
  'version.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-version3 --enable-libass --enable-libopenh264 --disable-libx264 --disable-libx265 --disable-libfdk-aac --disable-libvidstab',
  ].join('\n'),
  'codecs.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-version3 --enable-libass --enable-libopenh264',
    ' DEV.LS h264  H.264 (decoders: h264) (encoders: libopenh264 h264_mf)',
  ].join('\n'),
  'filters.txt': [
    'ffmpeg version 9.1-test',
    'configuration: --enable-version3 --enable-libass --enable-libopenh264',
    ' .. ass              V->V       Render ASS subtitles onto input video using the libass library.',
  ].join('\n'),
};

/** dirty 夹具必须逐条命中的六段违规原文（与 auditFfmpegBinaries 输出完全一致）。 */
const EXPECTED_VIOLATIONS = [
  'ffmpeg 编译配置包含 GPL 开关：--enable-gpl',
  'ffmpeg 编译配置包含 GPL 开关：--enable-libx264',
  'ffmpeg 编解码器清单残留 GPL 组件：libx264',
  'ffmpeg 滤镜清单残留 GPL 组件：vidstabdetect',
  'ffmpeg 缺少 libass 的 `ass` 滤镜，无法完成硬字幕烧录',
  'ffmpeg 缺少 `libopenh264` 软编兜底编码器',
];

const PASS_MESSAGE = '合规审计通过：零 GPL 传染';

/** 把一组夹具写入 `<baseDir>/<bucket>/`，返回该目录绝对路径。 */
function materialize(bucket, fixtures, baseDir) {
  const dir = join(baseDir, bucket);
  mkdirSync(dir, { recursive: true });
  for (const [name, body] of Object.entries(fixtures)) {
    writeFileSync(join(dir, name), body, 'utf8');
  }
  return dir;
}

/* -------------------------------------------------------------------------- */
/* 执行器                                                                      */
/* -------------------------------------------------------------------------- */

/**
 * 挑选一个可用的回归工作目录：先试系统临时目录，再回退仓库 `tmp/` 下带 pid 的目录。
 * 环境不可用时打印可读错误并以退出码 2 结束（与门禁本体「2 = 环境/工具链错误」对齐），
 * 绝不让 `mkdirSync` 的异常冒泡成未捕获崩溃。
 * @returns {string} 实际可用的工作目录
 */
function prepareWorkDir() {
  let lastDetail = 'unknown';
  for (const candidate of [WORK, FALLBACK_WORK]) {
    try {
      mkdirSync(candidate, { recursive: true });
      return candidate;
    } catch (error) {
      lastDetail = error?.code ?? (error instanceof Error ? error.message : String(error));
    }
  }
  console.log(`环境错误：无法创建回归临时目录（${lastDetail}）`);
  process.exit(2);
}

/**
 * 删除临时目录。Windows 上杀毒/索引进程可能短暂占用文件而抛 ENOTEMPTY，
 * 故统一走 `maxRetries` 线性退避重试，且永不向外抛错（清理失败不影响结论）。
 * @param {string} dir 待删除目录
 */
function purgeDir(dir) {
  try {
    rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    console.log(`    警告：临时目录清理失败 ${dir}（${detail}）`);
  }
}

/**
 * 以离线模式运行门禁本体，永不抛错。
 * @param {string} textDir 夹具目录
 * @returns {{ status: number|null, text: string }}
 */
function runAudit(textDir) {
  const args = [SCRIPT, '--skip-cargo', '--ffmpeg-text-dir', textDir];
  try {
    const stdout = execFileSync(process.execPath, args, {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    return { status: 0, text: String(stdout ?? '') };
  } catch (error) {
    const status =
      typeof error?.status === 'number'
        ? error.status
        : typeof error?.code === 'number'
          ? error.code
          : null;
    const stdout = typeof error?.stdout === 'string' ? error.stdout : '';
    const stderr = typeof error?.stderr === 'string' ? error.stderr : '';
    return { status, text: `${stdout}${stderr}` };
  }
}

/* -------------------------------------------------------------------------- */
/* 用例                                                                        */
/* -------------------------------------------------------------------------- */

function main() {
  const workDir = prepareWorkDir();
  purgeDir(workDir);

  const dirtyDir = materialize('dirty', DIRTY_FIXTURES, workDir);
  const cleanDir = materialize('clean', CLEAN_FIXTURES, workDir);

  const cases = [
    {
      name: 'dirty 夹具必须被拦截',
      dir: dirtyDir,
      expectedStatus: 1,
      verify(text) {
        const missing = EXPECTED_VIOLATIONS.filter((expected) => !text.includes(expected));
        for (const expected of missing) {
          console.log(`    缺少违规项：${expected}`);
        }
        return missing.length === 0;
      },
    },
    {
      name: 'clean 夹具必须放行',
      dir: cleanDir,
      expectedStatus: 0,
      verify(text) {
        if (text.includes(PASS_MESSAGE)) {
          return true;
        }
        console.log(`    缺少通过结语：${PASS_MESSAGE}`);
        return false;
      },
    },
  ];

  let passed = 0;
  for (const testCase of cases) {
    const { status, text } = runAudit(testCase.dir);
    const statusOk = status === testCase.expectedStatus;
    const contentOk = testCase.verify(text);
    const ok = statusOk && contentOk;

    if (!statusOk) {
      console.log(`    actual status = ${status === null ? 'null' : status}`);
    }
    if (ok) {
      passed += 1;
      console.log(`✓ ${testCase.name}`);
    } else {
      console.log(`✗ ${testCase.name}`);
    }
  }

  const total = cases.length;
  const failed = total - passed;
  if (failed === 0) {
    purgeDir(workDir);
    console.log(`回归用例通过：${passed} / ${total}`);
    process.exit(0);
  }
  // 失败时保留现场，便于人工排查实际生成的夹具与门禁输出。
  console.log(`现场保留于：${workDir}`);
  console.log(`回归用例失败：${failed} / ${total} 未通过`);
  process.exit(1);
}

main();
