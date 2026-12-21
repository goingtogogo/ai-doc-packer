// Turns a fixture's HTML into images that look like scans or phone photos, the way people
// really keep documents. Same aim as render.ts: the same seed gives the same bytes.
//
// How: Chromium takes a clean screenshot of the page, then a second "scene" page shows that
// screenshot tilted, tinted and covered in noise, and is screenshotted again. All the
// randomness (angles, light, noise) comes from the seed, never from Math.random or the clock.
// The noise is an SVG feTurbulence filter, which takes the seed as an attribute.

import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Browser } from "playwright";
import { PDFDocument } from "pdf-lib";
import { normalisePdf } from "./render.ts";

/**
 * - plain: the page as is (memes, which are images to begin with)
 * - scan:  flatbed scan, greyscale, slightly crooked, speckled
 * - photo: phone photo of a page lying on a desk: perspective, shadow, warm light, grain
 */
export type Look = "plain" | "scan" | "photo";

/** Page size in CSS pixels. A4 at 96 dpi by default. */
export interface PageSize {
  width: number;
  height: number;
}
export const A4: PageSize = { width: 794, height: 1123 };

/** FNV-1a: turns a file name into a seed, so each file's look is fixed by its name. */
export function seedFor(name: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < name.length; i++) {
    hash ^= name.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash;
}

/** Mulberry32: a tiny seeded random number generator. Returns numbers in [0, 1). */
export function seededRandom(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** The numbers that make one image look the way it does, all drawn from the seed. */
export interface LookParams {
  /** Rotation in degrees (the skew of a crooked scan or a hand-held phone). */
  tiltDeg: number;
  /** Phone only: how far the top of the page leans away from the camera, in degrees. */
  leanDeg: number;
  brightness: number;
  noiseSeed: number;
  noiseOpacity: number;
}

export function lookParams(look: Look, seed: number): LookParams {
  const rand = seededRandom(seed);
  // Two decimals, so the numbers written into the scene page are short and exact.
  const between = (lo: number, hi: number) => Math.round((lo + (hi - lo) * rand()) * 100) / 100;
  if (look === "scan") {
    return {
      tiltDeg: between(-1.5, 1.5),
      leanDeg: 0,
      brightness: between(0.96, 1.02),
      noiseSeed: Math.floor(rand() * 10000),
      noiseOpacity: between(0.1, 0.16),
    };
  }
  if (look === "photo") {
    return {
      tiltDeg: between(-6, 6),
      leanDeg: between(6, 14),
      brightness: between(0.88, 0.98),
      noiseSeed: Math.floor(rand() * 10000),
      noiseOpacity: between(0.12, 0.2),
    };
  }
  return { tiltDeg: 0, leanDeg: 0, brightness: 1, noiseSeed: 0, noiseOpacity: 0 };
}

// Rendering at 1.5x gives text a model can read without making the files huge.
const SCALE = 1.5;

/** Renders HTML to a PNG or JPG with the given look. */
export async function renderImage(
  browser: Browser,
  html: string,
  look: Look,
  seed: number,
  format: "png" | "jpg",
  size: PageSize = A4,
): Promise<Uint8Array> {
  const clean = await screenshot(browser, paddedHtml(html, size), size, "png");
  if (look === "plain") {
    return format === "png" ? clean : screenshot(browser, imageOnlyHtml(clean, size), size, "jpg");
  }
  const scene = sceneHtml(clean, look, lookParams(look, seed), size);
  const sceneSize = look === "photo" ? photoFrame(size) : size;
  return screenshot(browser, scene, sceneSize, format);
}

/** A scan saved as a PDF, as scanners and scanning apps do: one JPG on an A4 page. */
export async function renderScannedPdf(browser: Browser, html: string, seed: number, title: string): Promise<Uint8Array> {
  const jpg = await renderImage(browser, html, "scan", seed, "jpg");
  const doc = await PDFDocument.create({ updateMetadata: false });
  const image = await doc.embedJpg(jpg);
  // A4 in PDF points.
  const page = doc.addPage([595.28, 841.89]);
  page.drawImage(image, { x: 0, y: 0, width: 595.28, height: 841.89 });
  const saved = await doc.save({ useObjectStreams: false });
  // Same metadata step as every other PDF, so no clock value gets in.
  return normalisePdf(saved, title);
}

/**
 * Renders a phone photo and converts it to HEIC with macOS `sips`, as an iPhone would save it.
 * macOS only. The HEIC files are committed, so other systems never need to run this.
 */
export async function renderHeic(browser: Browser, html: string, seed: number): Promise<Uint8Array> {
  if (process.platform !== "darwin") {
    throw new Error("HEIC fixtures need macOS `sips`. Regenerate on a Mac; the committed files are used elsewhere.");
  }
  const jpg = await renderImage(browser, html, "photo", seed, "jpg");
  const dir = mkdtempSync(join(tmpdir(), "doc-packer-heic-"));
  try {
    const input = join(dir, "in.jpg");
    const output = join(dir, "out.heic");
    writeFileSync(input, jpg);
    execFileSync("sips", ["-s", "format", "heic", input, "--out", output], { stdio: "ignore" });
    return readFileSync(output);
  } finally {
    // Only the temp folder made above.
    rmSync(dir, { recursive: true, force: true });
  }
}

// ---------- pages and screenshots ----------

async function screenshot(browser: Browser, html: string, size: PageSize, format: "png" | "jpg"): Promise<Uint8Array> {
  // A fresh context each time, as in render.ts, so nothing carries over between images.
  const context = await browser.newContext({ viewport: size, deviceScaleFactor: SCALE });
  try {
    const page = await context.newPage();
    await page.setContent(html, { waitUntil: "load" });
    // "load" does not promise the embedded screenshot is decoded and painted yet; without
    // this wait an image now and then came out different on a rerun.
    await page.evaluate(async () => {
      await Promise.all([...document.images].map((img) => img.decode()));
      await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
    });
    const bytes =
      format === "png"
        ? await page.screenshot({ type: "png" })
        : await page.screenshot({ type: "jpeg", quality: 82 });
    return new Uint8Array(bytes);
  } finally {
    await context.close();
  }
}

/** Print margins don't apply on screen, so add them as padding before taking a screenshot. */
function paddedHtml(html: string, size: PageSize): string {
  const padding = size.width === A4.width && size.height === A4.height ? "68px 60px" : "16px";
  return html.replace(
    "</style>",
    `  html, body { background: #fff; } body { padding: ${padding}; overflow: hidden; }\n</style>`,
  );
}

function imageOnlyHtml(png: Uint8Array, size: PageSize): string {
  return `<!DOCTYPE html><html><body style="margin:0">
<img src="${dataUrl(png)}" style="display:block;width:${size.width}px;height:${size.height}px">
</body></html>`;
}

/** The photo is wider and taller than the page, so some desk shows around it. */
function photoFrame(size: PageSize): PageSize {
  return { width: Math.round(size.width * 1.2), height: Math.round(size.height * 1.15) };
}

function sceneHtml(png: Uint8Array, look: Look, p: LookParams, size: PageSize): string {
  const frame = look === "photo" ? photoFrame(size) : size;
  const noise = `<svg width="${frame.width}" height="${frame.height}" style="position:absolute;inset:0;opacity:${p.noiseOpacity};mix-blend-mode:multiply">
  <filter id="grain"><feTurbulence type="fractalNoise" baseFrequency="0.9" numOctaves="2" seed="${p.noiseSeed}"/><feColorMatrix type="saturate" values="0"/></filter>
  <rect width="100%" height="100%" filter="url(#grain)"/>
</svg>`;
  if (look === "scan") {
    return `<!DOCTYPE html><html><body style="margin:0;width:${frame.width}px;height:${frame.height}px;background:#f4f4f2;overflow:hidden;position:relative">
<img src="${dataUrl(png)}" style="position:absolute;inset:0;width:${size.width}px;height:${size.height}px;transform:rotate(${p.tiltDeg}deg) scale(0.97);filter:grayscale(1) contrast(1.15) brightness(${p.brightness})">
${noise}
</body></html>`;
  }
  // Phone photo: wooden-desk gradient, the page leaning back in perspective, soft shadow,
  // warm indoor light falling off towards the corners, and a little blur from the lens.
  return `<!DOCTYPE html><html><body style="margin:0;width:${frame.width}px;height:${frame.height}px;overflow:hidden;position:relative;
  background:linear-gradient(115deg,#6b4a2f 0%,#80583a 35%,#5e3f27 60%,#7a5537 100%)">
<div style="position:absolute;inset:0;display:flex;align-items:center;justify-content:center;perspective:1800px">
  <img src="${dataUrl(png)}" style="width:${size.width}px;height:${size.height}px;
    transform:rotateX(${p.leanDeg}deg) rotateZ(${p.tiltDeg}deg) scale(0.9);
    box-shadow:0 18px 40px rgba(0,0,0,0.55);
    filter:sepia(0.18) brightness(${p.brightness}) blur(0.6px)">
</div>
<div style="position:absolute;inset:0;background:radial-gradient(ellipse at 40% 35%,rgba(255,240,210,0.18) 0%,rgba(0,0,0,0) 45%,rgba(0,0,0,0.45) 100%)"></div>
${noise}
</body></html>`;
}

function dataUrl(png: Uint8Array): string {
  return `data:image/png;base64,${Buffer.from(png).toString("base64")}`;
}
