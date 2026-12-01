// meta.test.mjs — regression coverage for the page metadata every site page
// carries: <title>, meta description, <link rel="canonical">, Open Graph,
// and the Twitter card. The site is hand-written static HTML with no build
// step and no templating (site/README.md "No build step, on purpose"), so
// each page's <head> is an independent copy of the same tags. Nothing keeps
// those copies consistent with each other or with the assets they point at
// except this test.
//
// Every site/*.html found on disk is checked, rather than a hand-enumerated
// list of the current three pages, so a page added later cannot silently
// skip the guard (same domain-enumeration shape as csp.test.mjs and
// provisioner/secret-hygiene-coverage.test.mjs). The assertions are about
// PRESENCE and INTERNAL CONSISTENCY — title/description text, lengths, and
// exact wording are deliberately not pinned, so editing copy does not
// require editing this file.
//
// The `og:image` check is the one that would have caught a social card
// pointing at a 404: the URL has to be absolute https, under the production
// origin, and resolve to a real file inside site/.
//
// Plain `node`, zero dependencies (no package.json), matching this site's
// other *.test.mjs files. Run directly:
//
//   node site/meta.test.mjs

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

let checks = 0;
function ok(actual, label) {
  assert.equal(actual, true, label);
  checks++;
}

const siteDir = path.dirname(fileURLToPath(import.meta.url));
const SITE_ORIGIN = "https://jagoda.github.io/meshcadet/";

function readSite(relPath) {
  return readFileSync(path.join(siteDir, relPath), "utf-8");
}

/** Every `<name ...>` tag in `html` — quoted attribute values may contain ">". */
function readTags(html, name) {
  const re = new RegExp(`<${name}\\b(?:"[^"]*"|'[^']*'|[^'">])*>`, "gi");
  return html.match(re) ?? [];
}

/** Attribute name/value map for one tag, independent of attribute order. */
function attributes(tag) {
  const body = tag
    .replace(/^<\s*[^\s/>]+/, "")
    .replace(/\/?>\s*$/, "");
  const attrs = new Map();
  const re = /([^\s"'<>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
  let m;
  while ((m = re.exec(body)) !== null) {
    const name = m[1].toLowerCase();
    const value = m[2] ?? m[3] ?? m[4] ?? "";
    if (!attrs.has(name)) attrs.set(name, value);
  }
  return attrs;
}

/** Text content of a fragment, tags/comments stripped and whitespace collapsed. */
function textContent(fragment) {
  return fragment
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/<[^>]*>/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

/** Map of meta name/property (lower-cased) -> array of content values, in source order. */
function metaTags(html) {
  const byKey = new Map();
  for (const tag of readTags(html, "meta")) {
    const attrs = attributes(tag);
    const key = (attrs.get("property") ?? attrs.get("name") ?? "").toLowerCase();
    if (key === "") continue;
    const values = byKey.get(key) ?? [];
    values.push(attrs.get("content") ?? "");
    byKey.set(key, values);
  }
  return byKey;
}

function isAbsoluteHttps(value) {
  try {
    const url = new URL(value);
    return url.protocol === "https:" && url.hostname !== "";
  } catch {
    return false;
  }
}

function isFile(filePath) {
  try {
    return statSync(filePath).isFile();
  } catch {
    return false;
  }
}

const htmlFiles = readdirSync(siteDir)
  .filter((name) => name.endsWith(".html"))
  .sort();
ok(
  htmlFiles.length > 0,
  "found at least one site/*.html page (if 0, the enumeration below is broken — fix it, don't skip this test)"
);

const canonicalOwners = new Map();

for (const page of htmlFiles) {
  const html = readSite(page);
  const metas = metaTags(html);

  function requireMeta(key) {
    const values = metas.get(key) ?? [];
    ok(
      values.length === 1 && values[0].trim() !== "",
      `${page}: exactly one non-empty "${key}" meta tag (found ${values.length} tag(s): ${JSON.stringify(values)})`
    );
    return values[0] ?? "";
  }

  // 1. Non-empty <title>.
  const titles = [...html.matchAll(/<title\b[^>]*>([\s\S]*?)<\/title\s*>/gi)].map((m) =>
    textContent(m[1])
  );
  ok(
    titles.length === 1 && titles[0] !== "",
    `${page}: exactly one non-empty <title> (found ${titles.length} tag(s): ${JSON.stringify(titles)})`
  );

  // 2. Non-empty meta description.
  requireMeta("description");

  // 3. Exactly one canonical link, with an absolute https href.
  const canonicalHrefs = readTags(html, "link")
    .map(attributes)
    .filter((attrs) =>
      (attrs.get("rel") ?? "")
        .toLowerCase()
        .split(/\s+/)
        .includes("canonical")
    )
    .map((attrs) => attrs.get("href") ?? "");
  ok(
    canonicalHrefs.length === 1,
    `${page}: exactly one <link rel="canonical"> (found ${canonicalHrefs.length}: ${JSON.stringify(canonicalHrefs)})`
  );
  const canonical = canonicalHrefs[0] ?? "";
  ok(
    isAbsoluteHttps(canonical),
    `${page}: canonical href is an absolute https:// URL (found ${JSON.stringify(canonical)})`
  );

  // 4. Required Open Graph / Twitter card tags are present and non-empty.
  requireMeta("og:title");
  requireMeta("og:description");
  const ogImage = requireMeta("og:image");
  const ogUrl = requireMeta("og:url");
  requireMeta("twitter:card");

  // 5. og:url is byte-identical to canonical.
  ok(
    ogUrl === canonical,
    `${page}: og:url is byte-identical to the canonical href (og:url=${JSON.stringify(ogUrl)}, canonical=${JSON.stringify(canonical)})`
  );

  // 6. Canonical URLs are unique across pages.
  const owner = canonicalOwners.get(canonical);
  ok(
    owner === undefined,
    `${page}: canonical ${JSON.stringify(canonical)} is unique across pages (already used by ${owner})`
  );
  if (owner === undefined) canonicalOwners.set(canonical, page);

  // 7. og:image is absolute https, under the production origin, and points
  //    at a real file inside site/.
  ok(
    isAbsoluteHttps(ogImage),
    `${page}: og:image is an absolute https:// URL (found ${JSON.stringify(ogImage)})`
  );
  ok(
    ogImage.startsWith(SITE_ORIGIN),
    `${page}: og:image starts with the production origin ${SITE_ORIGIN} (found ${JSON.stringify(ogImage)})`
  );
  const imageRel = ogImage.startsWith(SITE_ORIGIN) ? ogImage.slice(SITE_ORIGIN.length) : "";
  const imagePath = path.resolve(siteDir, imageRel);
  ok(
    imageRel !== "" && imagePath.startsWith(siteDir + path.sep),
    `${page}: og:image path stays inside site/ (found ${JSON.stringify(imageRel)})`
  );
  ok(
    existsSync(imagePath),
    `${page}: og:image asset "site/${imageRel}" exists on disk (resolved ${imagePath})`
  );
  ok(
    isFile(imagePath),
    `${page}: og:image asset "site/${imageRel}" is a file, not a directory (resolved ${imagePath})`
  );

  // 8. Optional dimensions, when present, are the social-card size.
  for (const [key, expected] of [
    ["og:image:width", "1200"],
    ["og:image:height", "630"],
  ]) {
    const values = metas.get(key) ?? [];
    if (values.length === 0) continue;
    ok(
      values.length === 1 && values[0].trim() === expected,
      `${page}: ${key} is ${expected} when present (found ${JSON.stringify(values)})`
    );
  }
}

console.log(`meta.test: OK — ${checks} check(s) passed.`);
