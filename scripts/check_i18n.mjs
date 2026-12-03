#!/usr/bin/env node
/**
 * Pre-build i18n guard for src/locales/*.json and src/ components.
 * Blocks build when:
 *  1. Any locale file in src/locales/*.json has invalid JSON or duplicate keys.
 *  2. Any key is missing in any locale compared to the union of all keys.
 *  3. {placeholder} variables differ from 'zh' across locales.
 *  4. Any static t('key') call in src/ references an undefined key.
 *  5. (Unless --allow-cjk) Any UI-facing non-comment source line in src/ contains unlocalized CJK characters.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const LOCALES_DIR = path.join(ROOT, 'src', 'locales');
const I18N_PATH = path.join(ROOT, 'src', 'utils', 'i18n.ts');

function findDuplicateKeys(rawJson) {
  const duplicates = [];
  const seen = new Set();
  const keyRe = /^\s*"((?:\\.|[^"\\])*)"\s*:/gm;
  let m;
  while ((m = keyRe.exec(rawJson)) !== null) {
    const key = m[1];
    if (seen.has(key)) duplicates.push(key);
    else seen.add(key);
  }
  return duplicates;
}

function extractPlaceholders(value) {
  const matches = String(value).match(/\{[a-zA-Z0-9_]+\}/g) || [];
  return [...new Set(matches)].sort();
}

function walkFiles(dir, exts, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      walkFiles(full, exts, out);
    } else if (exts.some((ext) => entry.name.endsWith(ext))) {
      out.push(full);
    }
  }
  return out;
}

function findUnlocalizedCjkLines(filePath, content) {
  const rel = path.relative(ROOT, filePath);
  const lines = content.split(/\r?\n/);
  const hits = [];
  let inBlockComment = false;
  let inHtmlComment = false;

  for (let idx = 0; idx < lines.length; idx++) {
    const raw = lines[idx];
    const trimmed = raw.trim();

    if (trimmed.includes('i18n-ignore')) continue;

    if (inBlockComment) {
      if (trimmed.includes('*/')) inBlockComment = false;
      continue;
    }
    if (inHtmlComment) {
      if (trimmed.includes('-->')) inHtmlComment = false;
      continue;
    }
    if (trimmed.startsWith('/*')) {
      if (!trimmed.includes('*/')) inBlockComment = true;
      continue;
    }
    if (trimmed.startsWith('<!--')) {
      if (!trimmed.includes('-->')) inHtmlComment = true;
      continue;
    }
    if (trimmed.startsWith('//') || trimmed.startsWith('*')) continue;

    // Strip inline trailing JS/TS comments or HTML comments before checking for CJK
    let code = raw.replace(/<!--[\s\S]*?-->/g, '');
    if (!code.includes('http://') && !code.includes('https://')) {
      code = code.replace(/(^|\s)\/\/.*$/, '');
    }

    if (/[\u4e00-\u9fff]/.test(code)) {
      hits.push(`${rel}:${idx + 1}: ${trimmed.slice(0, 100)}`);
    }
  }
  return hits;
}

function main() {
  const allowCjk = process.argv.includes('--allow-cjk');
  const strictAllCjk = process.argv.includes('--strict-cjk');

  if (!fs.existsSync(LOCALES_DIR)) {
    console.error('[i18n-check] Missing src/locales directory');
    process.exit(1);
  }

  const localeFiles = fs
    .readdirSync(LOCALES_DIR)
    .filter((f) => f.endsWith('.json'))
    .sort();

  if (localeFiles.length === 0) {
    console.error('[i18n-check] No *.json files found in src/locales');
    process.exit(1);
  }

  const locales = {};
  let hasError = false;

  for (const file of localeFiles) {
    const name = file.replace(/\.json$/, '');
    const fullPath = path.join(LOCALES_DIR, file);
    const raw = fs.readFileSync(fullPath, 'utf8');
    const dups = findDuplicateKeys(raw);
    if (dups.length > 0) {
      console.error(`[i18n-check] Duplicate keys in '${name}': ${dups.join(', ')}`);
      hasError = true;
    }
    try {
      const parsed = JSON.parse(raw);
      locales[name] = new Map(Object.entries(parsed));
    } catch (err) {
      console.error(`[i18n-check] Invalid JSON in ${file}: ${err.message}`);
      process.exit(1);
    }
  }

  const baseName = locales.zh ? 'zh' : Object.keys(locales)[0];
  const allKeys = new Set();
  for (const entries of Object.values(locales)) {
    for (const k of entries.keys()) allKeys.add(k);
  }

  for (const [name, entries] of Object.entries(locales)) {
    const missing = [...allKeys].filter((k) => !entries.has(k));
    if (missing.length > 0) {
      console.error(
        `[i18n-check] Missing ${missing.length} key(s) in '${name}': ${missing.slice(0, 15).join(', ')}${missing.length > 15 ? ' ...' : ''}`
      );
      if (name === 'zh-TW') {
        console.error(`  Hint: run 'python3 scripts/sync_i18n_tw.py' to auto-sync zh-TW from zh.`);
      }
      hasError = true;
    }
  }

  for (const key of locales[baseName].keys()) {
    const basePh = extractPlaceholders(locales[baseName].get(key));
    for (const [name, entries] of Object.entries(locales)) {
      if (name === baseName) continue;
      const val = entries.get(key);
      if (val === undefined) continue;
      const ph = extractPlaceholders(val);
      if (JSON.stringify(basePh) !== JSON.stringify(ph)) {
        console.error(
          `[i18n-check] Placeholder mismatch for '${key}' in '${name}': expected [${basePh.join(', ')}], got [${ph.join(', ')}]`
        );
        hasError = true;
      }
    }
  }

  // Verify static t('key') references in src/
  const srcFiles = walkFiles(path.join(ROOT, 'src'), ['.vue', '.ts']);
  const callRe = /\bt\(\s*'([a-zA-Z0-9_]+)'/g;
  const dangling = [];
  const cjkHits = [];
  for (const file of srcFiles) {
    if (file === I18N_PATH) continue;
    const text = fs.readFileSync(file, 'utf8');
    let m;
    while ((m = callRe.exec(text)) !== null) {
      const key = m[1];
      if (!locales[baseName].has(key)) {
        dangling.push(`${path.relative(ROOT, file)}: ${key}`);
      }
    }
    if (!allowCjk && (file.endsWith('.vue') || strictAllCjk)) {
      cjkHits.push(...findUnlocalizedCjkLines(file, text));
    }
  }

  if (dangling.length > 0) {
    console.error(`[i18n-check] Undefined t('key') references found:\n  ${dangling.join('\n  ')}`);
    hasError = true;
  }

  if (cjkHits.length > 0) {
    console.error(
      `[i18n-check] Unlocalized CJK UI strings found (${cjkHits.length}):\n  ${cjkHits.slice(0, 30).join('\n  ')}${cjkHits.length > 30 ? `\n  ... and ${cjkHits.length - 30} more` : ''}`
    );
    hasError = true;
  }

  if (hasError) {
    process.exit(1);
  }
  console.log(`[i18n-check] OK (${allKeys.size} keys across ${Object.keys(locales).join(', ')})`);
}

main();
