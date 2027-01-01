#!/usr/bin/env node
/**
 * Sendana Karaoke Pro — Lean Anti-Regression Gate (Zero Dependencies)
 *
 * Checks:
 *   1. Secret & Merge-Conflict Hygiene across source & workflow files
 *   2. Inline <script> JS syntax validation for vanilla HTML surfaces (ui/*.html, public/remote.html)
 *   3. Rust unit & contract tests (`cargo test --manifest-path src-tauri/Cargo.toml`) unless `--no-rust`
 */

import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { spawnSync } from "node:child_process";

const ROOT = process.cwd();
const skipRust = process.argv.includes("--no-rust");

const TEXT_SCAN_DIRS = ["src-tauri/src", "ui", "public", "scripts", ".github"];
const TEXT_EXTS = new Set([".rs", ".html", ".js", ".mjs", ".css", ".json", ".yml", ".yaml", ".toml"]);
const HTML_TARGETS = ["ui/controller.html", "ui/player.html", "public/remote.html"];

const SECRET_PATTERNS = [
  { name: "GitHub PAT", re: /\bgh[pousr]_[A-Za-z0-9]{20,}\b/ },
  { name: "Private Key Block", re: /-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----/ },
  { name: "AWS Access Key", re: /\bAKIA[0-9A-Z]{16}\b/ },
];

const CONFLICT_RE = /^(<{7}|={7}|>{7})(?:\s|$)/m;

function walk(dir, out = []) {
  const full = path.join(ROOT, dir);
  if (!fs.existsSync(full)) return out;
  for (const entry of fs.readdirSync(full, { withFileTypes: true })) {
    const rel = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "node_modules" || entry.name === "target" || entry.name === ".git") continue;
      walk(rel, out);
    } else if (TEXT_EXTS.has(path.extname(entry.name))) {
      out.push(rel);
    }
  }
  return out;
}

const results = [];
let hasFailure = false;

// 1. Secret & Merge-Conflict Guard
{
  const files = TEXT_SCAN_DIRS.flatMap((d) => walk(d));
  const findings = [];
  for (const rel of files) {
    if (rel === "scripts/gate.mjs") continue;
    const content = fs.readFileSync(path.join(ROOT, rel), "utf8");
    if (CONFLICT_RE.test(content)) {
      findings.push(`${rel}: unresolved git merge conflict marker`);
    }
    for (const { name, re } of SECRET_PATTERNS) {
      if (re.test(content)) {
        findings.push(`${rel}: potential secret detected (${name})`);
      }
    }
  }
  if (findings.length > 0) {
    hasFailure = true;
    results.push(["Secret & Conflict Guard", "FAIL", findings.join("; ")]);
  } else {
    results.push(["Secret & Conflict Guard", "PASS", `${files.length} files clean`]);
  }
}

// 2. Vanilla HTML Inline <script> Syntax Guard
{
  const scriptErrors = [];
  let checkedBlocks = 0;
  for (const rel of HTML_TARGETS) {
    const abs = path.join(ROOT, rel);
    if (!fs.existsSync(abs)) {
      scriptErrors.push(`${rel}: missing expected HTML surface`);
      continue;
    }
    const html = fs.readFileSync(abs, "utf8");
    const matches = [...html.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)];
    for (let i = 0; i < matches.length; i++) {
      const code = matches[i][1].trim();
      if (!code) continue;
      checkedBlocks++;
      try {
        new vm.Script(code, { filename: `${rel}#script-${i + 1}` });
      } catch (err) {
        scriptErrors.push(`${rel}#script-${i + 1}: ${err.message}`);
      }
    }
  }
  if (scriptErrors.length > 0) {
    hasFailure = true;
    results.push(["HTML Inline JS Syntax", "FAIL", scriptErrors.join("; ")]);
  } else {
    results.push(["HTML Inline JS Syntax", "PASS", `${checkedBlocks} script block(s) across ${HTML_TARGETS.length} HTML files`]);
  }
}

// 2b. DJ & TV Text Decoupling + Media Preview & Perf Contract Guard
{
  const contractErrors = [];
  const controllerHtml = fs.readFileSync(path.join(ROOT, "ui/controller.html"), "utf8");
  const remoteHtml = fs.readFileSync(path.join(ROOT, "public/remote.html"), "utf8");
  for (const [rel, html] of [["ui/controller.html", controllerHtml], ["public/remote.html", remoteHtml]]) {
    if (/if\s*\(\s*txt\s*&&\s*mode\s*===\s*["']off["']\s*\)/.test(html)) {
      contractErrors.push(`${rel}: forbidden auto-force textMode="marquee" detected`);
    }
  }
  const requiredPreviewIds = [
    "venueLogoPreviewImg",
    "idleVideoPreview",
    "djVideoPreview",
    "previewBg",
    "previewDeck",
    "previewLogo",
  ];
  for (const id of requiredPreviewIds) {
    if (!controllerHtml.includes(`id="${id}"`)) {
      contractErrors.push(`ui/controller.html: missing media preview element #${id}`);
    }
  }
  for (const vidId of ["idleVideoPreview", "djVideoPreview"]) {
    const tagMatch = controllerHtml.match(new RegExp(`<video[^>]*id="${vidId}"[^>]*>`, "i"));
    if (!tagMatch) {
      contractErrors.push(`ui/controller.html: missing <video id="${vidId}">`);
    } else {
      if (/\bautoplay\b/i.test(tagMatch[0])) {
        contractErrors.push(`ui/controller.html: #${vidId} must not autoplay`);
      }
      if (!/preload="metadata"/i.test(tagMatch[0])) {
        contractErrors.push(`ui/controller.html: #${vidId} must use preload="metadata"`);
      }
    }
  }
  const playerHtml = fs.readFileSync(path.join(ROOT, "ui/player.html"), "utf8");
  if (!playerHtml.includes("idleWelcomeTop") || !playerHtml.includes("idleWelcomeBottom") || !playerHtml.includes("idleCreditText")) {
    contractErrors.push("ui/player.html: missing idle branding elements");
  }
  if (!playerHtml.includes("startSeamlessLoop") || !playerHtml.includes("stopSeamlessLoop")) {
    contractErrors.push("ui/player.html: missing rAF idle pause helpers (startSeamlessLoop/stopSeamlessLoop)");
  }
  const logoPath = path.join(ROOT, "public/sendana-logo.png");
  if (fs.existsSync(logoPath)) {
    const logoBytes = fs.statSync(logoPath).size;
    if (logoBytes > 300 * 1024) {
      contractErrors.push(`public/sendana-logo.png exceeds 300 KB budget (${Math.round(logoBytes / 1024)} KB)`);
    }
  }
  const requiredMixerControllerIds = [
    "mixerPane",
    "ctrlVocalFader",
    "ctrlVocalMuteBtn",
    "ctrlClipLed",
    "vocalAudioSettingsCard",
    "ctrlPresetPill",
    "fxPane",
    "ctrlFxWetFader",
    "ctrlFxBypassBtn",
  ];
  for (const id of requiredMixerControllerIds) {
    if (!controllerHtml.includes(`id="${id}"`)) {
      contractErrors.push(`ui/controller.html: missing mixer/fx element #${id}`);
    }
  }
  if (!/if\s*\(\s*appSettingsOpen\s*\|\|\s*activeView\s*!==\s*["']search["']\s*\)/.test(controllerHtml)) {
    contractErrors.push("ui/controller.html: syncBrowseBounds must hide yt-browse when activeView !== 'search'");
  }
  if (
    !controllerHtml.includes('"get_vocal_fx"') ||
    !controllerHtml.includes('"set_vocal_fx"') ||
    !controllerHtml.includes('"fx-updated"')
  ) {
    contractErrors.push("ui/controller.html: missing get_vocal_fx/set_vocal_fx invoke or fx-updated listener");
  }
  if (/selected_slot/.test(controllerHtml)) {
    contractErrors.push("ui/controller.html: selected_slot must remain local UI state and never appear in API payload");
  }
  if (!/if\s*\(\s*isMixer\s*\)\s*\{\s*connectCtrlMixerSse\(\);\s*\}\s*else\s*\{\s*disconnectCtrlMixerSse\(\);\s*\}/.test(controllerHtml)) {
    contractErrors.push("ui/controller.html: meter SSE must connect only when isMixer and disconnect in else");
  }
  const requiredMixerRemoteIds = [
    "mixerView",
    "rmxVocalFader",
    "rmxVocalMuteBtn",
    "rmxClipLed",
    "rmxPresetPill",
    "fxView",
    "rmxFxWetFader",
    "rmxFxBypassBtn",
  ];
  for (const id of requiredMixerRemoteIds) {
    if (!remoteHtml.includes(`id="${id}"`)) {
      contractErrors.push(`public/remote.html: missing mixer/fx element #${id}`);
    }
  }
  if (!remoteHtml.includes('"/api/audio/fx"') || !remoteHtml.includes('addEventListener("fx"')) {
    contractErrors.push("public/remote.html: missing /api/audio/fx or SSE 'fx' listener");
  }
  if (/selected_slot/.test(remoteHtml)) {
    contractErrors.push("public/remote.html: selected_slot must remain local UI state and never appear in API payload");
  }
  if (!/if\s*\(\s*isMixer\s*\)\s*\{\s*connectRmxSse\(\);\s*\}\s*else\s*\{\s*disconnectRmxSse\(\);\s*\}/.test(remoteHtml)) {
    contractErrors.push("public/remote.html: meter SSE must connect only when isMixer and disconnect in else");
  }
  if (contractErrors.length > 0) {
    hasFailure = true;
    results.push(["UI & Media Contract Guard", "FAIL", contractErrors.join("; ")]);
  } else {
    results.push(["UI & Media Contract Guard", "PASS", "6 media previews (no autoplay), rAF idle guard, logo <= 300 KB, mixer/fx panes + yt-browse & SSE guards"]);
  }
}

// 3. Rust Anti-Regression Tests
if (!skipRust) {
  const cargo = spawnSync("cargo", ["test", "--manifest-path", "src-tauri/Cargo.toml"], {
    cwd: ROOT,
    stdio: "inherit",
  });
  if (cargo.error) {
    hasFailure = true;
    results.push(["Rust Unit & Contract Tests", "FAIL", `cargo spawn error: ${cargo.error.message}`]);
  } else if (cargo.status !== 0) {
    hasFailure = true;
    results.push(["Rust Unit & Contract Tests", "FAIL", `cargo test exited with code ${cargo.status}`]);
  } else {
    results.push(["Rust Unit & Contract Tests", "PASS", "cargo test --manifest-path src-tauri/Cargo.toml -> PASS"]);
  }
} else {
  results.push(["Rust Unit & Contract Tests", "SKIPPED", "--no-rust flag set (runs in CI windows-latest)"]);
}

console.log("\n### 📋 The Proof & Verification Evidence\n");
console.log("| Gate / Check | Status | Concrete Evidence Used |");
console.log("| :--- | :---: | :--- |");
for (const [name, status, detail] of results) {
  console.log(`| **${name}** | ${status} | ${detail} |`);
}
console.log("");

if (hasFailure) {
  process.exit(1);
}
