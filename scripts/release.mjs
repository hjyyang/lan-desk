#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { execSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

const pkgPath = path.join(rootDir, "package.json");
const tauriConfPath = path.join(rootDir, "src-tauri", "tauri.conf.json");
const cargoTomlPath = path.join(rootDir, "src-tauri", "Cargo.toml");
const cargoLockPath = path.join(rootDir, "src-tauri", "Cargo.lock");

function run(cmd, opts = {}) {
  return execSync(cmd, {
    cwd: rootDir,
    encoding: "utf8",
    stdio: opts.silent ? "pipe" : "inherit",
  });
}

function parseSemver(v) {
  const clean = v.trim().replace(/^v/i, "");
  const m = /^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?$/.exec(clean);
  if (!m) return null;
  return {
    major: Number(m[1]),
    minor: Number(m[2]),
    patch: Number(m[3]),
    prerelease: m[4] || "",
    raw: clean,
  };
}

function resolveTargetVersion(currentStr, arg) {
  const cur = parseSemver(currentStr);
  if (!cur) {
    throw new Error(`当前 package.json 版本号格式无效: ${currentStr}`);
  }
  const mode = (arg || "patch").trim();
  if (mode === "patch") {
    return `${cur.major}.${cur.minor}.${cur.patch + 1}`;
  }
  if (mode === "minor") {
    return `${cur.major}.${cur.minor + 1}.0`;
  }
  if (mode === "major") {
    return `${cur.major + 1}.0.0`;
  }
  const explicit = parseSemver(mode);
  if (!explicit) {
    throw new Error(
      `无效的版本参数 "${mode}"。\n用法示例：\n  pnpm release          (默认小版本 +1，即 patch)\n  pnpm release patch    (0.1.3 -> 0.1.4)\n  pnpm release minor    (0.1.3 -> 0.2.0)\n  pnpm release major    (0.1.3 -> 1.0.0)\n  pnpm release 0.1.5    (指定具体版本号)`
    );
  }
  return explicit.raw;
}

function syncVersionFiles(nextVersion) {
  // 1. package.json
  const pkgRaw = fs.readFileSync(pkgPath, "utf8");
  const pkgEol = pkgRaw.includes("\r\n") ? "\r\n" : "\n";
  const pkgJson = JSON.parse(pkgRaw);
  pkgJson.version = nextVersion;
  fs.writeFileSync(pkgPath, JSON.stringify(pkgJson, null, 2).replace(/\n/g, pkgEol) + pkgEol);

  // 2. src-tauri/tauri.conf.json
  const tauriRaw = fs.readFileSync(tauriConfPath, "utf8");
  const tauriEol = tauriRaw.includes("\r\n") ? "\r\n" : "\n";
  const tauriJson = JSON.parse(tauriRaw);
  tauriJson.version = nextVersion;
  fs.writeFileSync(
    tauriConfPath,
    JSON.stringify(tauriJson, null, 2).replace(/\n/g, tauriEol) + tauriEol
  );

  // 3. src-tauri/Cargo.toml
  const cargoToml = fs.readFileSync(cargoTomlPath, "utf8");
  const updatedCargoToml = cargoToml.replace(
    /^(\[package\][\s\S]*?\r?\nversion\s*=\s*")[^"]+(")/m,
    `$1${nextVersion}$2`
  );
  fs.writeFileSync(cargoTomlPath, updatedCargoToml);

  // 4. src-tauri/Cargo.lock
  if (fs.existsSync(cargoLockPath)) {
    const cargoLock = fs.readFileSync(cargoLockPath, "utf8");
    const updatedCargoLock = cargoLock.replace(
      /(\[\[package\]\]\r?\nname = "lan-desk"\r?\nversion = ")[^"]+(")/,
      `$1${nextVersion}$2`
    );
    fs.writeFileSync(cargoLockPath, updatedCargoLock);
  }
}

function main() {
  const args = process.argv.slice(2);
  const dryRun = args.includes("--dry-run");
  const noPush = args.includes("--no-push");
  const syncOnlyIdx = args.indexOf("--sync-only");

  // CI 兜底模式：仅根据传入 Tag（参数或环境变量 TARGET_TAG）同步写入四个文件的版本号，并在配置了签名私钥时自动开启更新包签名，不做 git 提交/推送
  if (syncOnlyIdx !== -1) {
    const nextArg = args[syncOnlyIdx + 1];
    const rawTag = (
      (nextArg && !nextArg.startsWith("--") ? nextArg : "") ||
      process.env.TARGET_TAG ||
      ""
    ).trim();
    const parsed = parseSemver(rawTag);
    if (parsed) {
      const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));
      if (pkg.version === parsed.raw) {
        console.log(`[release] 当前代码版本号已与 Tag 一致 (${parsed.raw})`);
      } else {
        syncVersionFiles(parsed.raw);
        console.log(`[release] 已从 Tag "${rawTag}" 自动同步构建版本号为 ${parsed.raw}`);
      }
    } else {
      console.log(`[release] 跳过版本号覆盖（Tag "${rawTag}" 不是标准语义化版本号）`);
    }

    if ((process.env.TAURI_SIGNING_PRIVATE_KEY || "").trim()) {
      const tauriRaw = fs.readFileSync(tauriConfPath, "utf8");
      const tauriEol = tauriRaw.includes("\r\n") ? "\r\n" : "\n";
      const tauriJson = JSON.parse(tauriRaw);
      tauriJson.bundle = tauriJson.bundle || {};
      tauriJson.bundle.createUpdaterArtifacts = true;
      fs.writeFileSync(
        tauriConfPath,
        JSON.stringify(tauriJson, null, 2).replace(/\n/g, tauriEol) + tauriEol
      );
      console.log("[release] 检测到 TAURI_SIGNING_PRIVATE_KEY，已自动开启 createUpdaterArtifacts 签名打包");
    } else {
      console.log("[release] 未配置 TAURI_SIGNING_PRIVATE_KEY，跳过更新签名产物生成");
    }
    return;
  }

  const allowDirty = args.includes("--allow-dirty");
  const positional = args.filter((a) => !a.startsWith("--"));
  const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));
  const currentVersion = pkg.version;
  const nextVersion = resolveTargetVersion(currentVersion, positional[0]);
  const tagName = `v${nextVersion}`;

  console.log(`\n🚀 准备发布 LAN Desk: ${currentVersion} -> ${nextVersion} (Tag: ${tagName})`);

  if (dryRun) {
    console.log("🔍 [--dry-run] 仅预览，未修改任何文件或执行 Git 操作：");
    console.log("   1. 同步更新 package.json / src-tauri/tauri.conf.json / Cargo.toml / Cargo.lock");
    console.log(`   2. git commit -m "chore: 发布 ${tagName}"`);
    console.log(`   3. git tag ${tagName}`);
    if (!noPush) {
      console.log(`   4. git push && git push origin ${tagName}`);
    }
    return;
  }

  // 1. 检查工作区是否干净，防止半成品代码误混入发版提交
  const dirty = run("git status --porcelain", { silent: true }).trim();
  if (dirty && !allowDirty) {
    console.error(
      "\n❌ 当前 Git 工作区存在未提交的修改，请先提交功能代码后再执行发版（或加 --allow-dirty 一并打包提交）：\n" +
        dirty
    );
    process.exit(1);
  }

  // 2. 检查本地和远端是否已存在同名 Tag
  const localTags = run(`git tag -l "${tagName}"`, { silent: true }).trim();
  if (localTags) {
    console.error(`\n❌ 本地已存在标签 ${tagName}，请换一个新版本号（例如 pnpm release patch）。`);
    process.exit(1);
  }

  if (!noPush) {
    try {
      const remoteTag = run(`git ls-remote --tags origin "refs/tags/${tagName}"`, {
        silent: true,
      }).trim();
      if (remoteTag) {
        console.error(`\n❌ 远程仓库已存在标签 ${tagName}，请换一个新版本号。`);
        process.exit(1);
      }
    } catch {
      // 离线或无法探测远端时交由后续 push 步骤报告
    }
  }

  // 3. 一次性同步全部版本号文件
  syncVersionFiles(nextVersion);
  console.log(`✅ 已同步更新版本号至 ${nextVersion}`);

  // 4. 提交并打 Tag
  run("git add package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock");
  if (allowDirty) {
    run("git add -A");
  }
  run(`git commit -m "chore: 发布 ${tagName}"`);
  run(`git tag ${tagName}`);
  console.log(`✅ 已创建提交与标签 ${tagName}`);

  // 5. 推送分支与 Tag 自动触发 GitHub Actions 打包
  if (!noPush) {
    const branch = run("git rev-parse --abbrev-ref HEAD", { silent: true }).trim() || "master";
    console.log(`📤 正在推送 ${branch} 分支与 ${tagName} 标签至远程...`);
    run(`git push origin ${branch}`);
    run(`git push origin ${tagName}`);
    console.log(`\n🎉 ${tagName} 已推送完成！GitHub Actions 正在自动打包并上传四端安装包。`);
  } else {
    console.log(`\n✅ 已在本地完成提交与打标（--no-push 未推送远程）。`);
  }
}

try {
  main();
} catch (err) {
  console.error(`\n❌ 发版失败: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
