// Draws Slate's icon from code: the suite's dark rounded tile with three lines of text in teal
// and the cursor, in white, after the last; and the icons text files get. Writes
// platforms/windows/res/slate.ico, file.ico and file-dark.ico,
// assets/icon.png and assets/icon.svg. Run with: node scripts/gen_icon.mjs
import { writeFileSync } from "node:fs";
import { crc32, deflateSync } from "node:zlib";

const at = (p) => new URL(`../${p}`, import.meta.url);

// The design, in a 1024 × 1024 box. Each shape gives the distance from a point to its edge,
// negative inside, and writes itself as SVG.
// A line with round ends.
const bar = (x1, y1, x2, y2, w) => ({
  sd: (x, y) => {
    const dx = x2 - x1;
    const dy = y2 - y1;
    const t = Math.max(0, Math.min(1, ((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy)));
    return Math.hypot(x - x1 - dx * t, y - y1 - dy * t) - w / 2;
  },
  svg: (fill) => `<path d="M${x1} ${y1}L${x2} ${y2}" stroke="${fill}" stroke-width="${w}" stroke-linecap="round"/>`,
});

// The tile is the same graphite in every app of the suite. The mark is this app's colour, light
// at the top and deep at the bottom, with one part in white.
const TILE = [[0x2f, 0x2f, 0x36], [0x19, 0x19, 0x1d]];
const WHITE = [0xf4, 0xf4, 0xf5];
const COLOUR = [[0x5e, 0xea, 0xd4], [0x14, 0xb8, 0xa6]];
// Each part of the mark, and whether it is the white one. Three lines of text, each shorter than
// the one above, and the cursor after the last.
const MARK = [
  [bar(292, 356, 716, 356, 88), false],
  [bar(292, 496, 610, 496, 88), false],
  [bar(292, 636, 430, 636, 88), false],
  [bar(566, 590, 566, 682, 84), true],
];
// Three thin lines blur together below 32px, so the smallest sizes keep two, heavier.
const SMALL_MARK = [
  [bar(304, 400, 720, 400, 124), false],
  [bar(304, 624, 440, 624, 124), false],
  [bar(632, 578, 632, 670, 116), true],
];

// How the tile sits in the square, and how big the mark is drawn.
const LAYOUTS = {
  normal: { inset: 72, scale: 1.1, hairlines: true, mark: MARK },
  // 24px and below: the tile fills more of the square and the mark is bolder, with no hairlines.
  small: { inset: 28, scale: 1.22, hairlines: false, mark: SMALL_MARK },
};

const clamp = (v) => Math.max(0, Math.min(1, v));
const mix = (a, b, t) => a.map((v, i) => v + (b[i] - v) * clamp(t));
const hex = (c) => `#${c.map((v) => v.toString(16).padStart(2, "0")).join("")}`;

// The distance from (x, y) to the edge of a rounded box, negative inside.
function boxSd(x, y, left, top, right, bottom, radius) {
  const qx = Math.abs(x - (left + right) / 2) - ((right - left) / 2 - radius);
  const qy = Math.abs(y - (top + bottom) / 2) - ((bottom - top) / 2 - radius);
  return Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0) - radius;
}

// One point of the app icon, at (x, y) in its 1024 box, where one pixel is `unit` of the box:
// its colour and coverage, or null outside the tile.
function tilePixel(x, y, unit, l) {
  const side = 1024 - l.inset * 2;
  const radius = Math.round(side * 0.25);
  const edge = boxSd(x, y, l.inset, l.inset, 1024 - l.inset, 1024 - l.inset, radius);
  const inside = clamp(0.5 - edge * unit);
  if (inside === 0) return null;
  let c = mix(TILE[0], TILE[1], (y - l.inset) / side);
  if (l.hairlines) {
    // A thin band just inside the edge: faint all round, brighter at the top, gone by half way down.
    const band = inside - clamp(0.5 - (edge + 4) * unit);
    const lit = 0.16 * (1 - clamp((y - l.inset - 2) / ((side - 4) / 2)));
    c = mix(mix(c, [255, 255, 255], band * 0.07), [255, 255, 255], band * lit);
  }
  // The mark is drawn larger than its numbers, about the middle of the square.
  const mx = (x - 512) / l.scale + 512;
  const my = (y - 512) / l.scale + 512;
  const colour = mix(COLOUR[0], COLOUR[1], (my - 230) / 570);
  for (const [shape, white] of l.mark) c = mix(c, white ? WHITE : colour, 0.5 - shape.sd(mx, my) * l.scale * unit);
  return [c, inside];
}

// The app icon at `size` pixels, as RGBA with straight alpha.
function render(size) {
  const l = size <= 24 ? LAYOUTS.small : LAYOUTS.normal;
  const unit = size / 1024;
  const out = new Uint8Array(size * size * 4);
  for (let row = 0; row < size; row++) {
    for (let col = 0; col < size; col++) {
      const p = tilePixel((col + 0.5) / unit, (row + 0.5) / unit, unit, l);
      if (p) out.set([...p[0].map(Math.round), Math.round(p[1] * 255)], (row * size + col) * 4);
    }
  }
  return out;
}

// The icons text files get in File Explorer: a page with its corner folded, and Slate's mark
// (three lines of text and the cursor) as the writing on it. There's a light page and a dark one;
// Slate's settings choose which Explorer shows.
const PAGE = { left: 200, top: 64, right: 824, bottom: 960, radius: 72, fold: 224 };
const PAGE_STYLES = {
  light: {
    fill: [[0xfc, 0xfc, 0xfd], [0xee, 0xee, 0xf1]],
    edge: [0xa9, 0xa9, 0xb2],
    fold: [0xdc, 0xdc, 0xe2],
    // A deeper teal than the tile's, which washes out on white. The cursor is dark to be seen.
    colour: [[0x2d, 0xd4, 0xbf], [0x0d, 0x94, 0x88]],
    caret: TILE[1],
  },
  dark: {
    // The same graphite as the app tile, with a lighter edge so it shows on Explorer's dark mode.
    fill: TILE,
    edge: [0x5a, 0x5a, 0x66],
    fold: [0x44, 0x44, 0x4e],
    colour: COLOUR,
    caret: WHITE,
  },
};
// Where the mark sits on the page: moved down past the fold, about the page's middle.
const DOC_MARK = { dx: 8, dy: 56 };
// Below 32px, three lines still, but thicker, with their edges on whole pixels at 16px (64 units
// a pixel) so they stay sharp. In page units, not moved like the big mark.
const DOC_MARK_SMALL = [
  [bar(320, 384, 704, 384, 128), false],
  [bar(320, 576, 640, 576, 128), false],
  [bar(320, 768, 384, 768, 128), false],
  [bar(576, 736, 576, 800, 128), true],
];

function renderDoc(size, style) {
  const unit = size / 1024;
  const small = size <= 24;
  // Never thinner than about one pixel.
  const edgeWidth = Math.max(20, 1.1 / unit);
  const { left, top, right, bottom, radius, fold } = PAGE;
  const out = new Uint8Array(size * size * 4);
  for (let row = 0; row < size; row++) {
    for (let col = 0; col < size; col++) {
      const x = (col + 0.5) / unit;
      const y = (row + 0.5) / unit;
      // The page: a rounded box with its top right corner cut off along a diagonal.
      const cut = (x - y - (right - fold - top)) / Math.SQRT2;
      const page = Math.max(boxSd(x, y, left, top, right, bottom, radius), cut);
      const cover = clamp(0.5 - page * unit);
      if (cover === 0) continue;
      let c = mix(style.fill[0], style.fill[1], (y - top) / (bottom - top));
      // The fold: a triangle in the cut corner, with its crease.
      const foldSd = Math.max(right - fold - x, y - (top + fold), cut);
      c = mix(c, style.fold, 0.5 - foldSd * unit);
      c = mix(c, style.edge, 0.5 - (Math.abs(cut) - edgeWidth / 2) * unit);
      // The outline, just inside the page's edge.
      c = mix(c, style.edge, 0.5 - (-page - edgeWidth) * unit);
      const mx = small ? x : x - DOC_MARK.dx;
      const my = small ? y : y - DOC_MARK.dy;
      const colour = mix(style.colour[0], style.colour[1], (my - 230) / 570);
      for (const [shape, caret] of small ? DOC_MARK_SMALL : MARK) c = mix(c, caret ? style.caret : colour, 0.5 - shape.sd(mx, my) * unit);
      out.set([...c.map(Math.round), Math.round(cover * 255)], (row * size + col) * 4);
    }
  }
  return out;
}
const lightPage = (size) => renderDoc(size, PAGE_STYLES.light);
const darkPage = (size) => renderDoc(size, PAGE_STYLES.dark);

function png(size, draw = render) {
  const rgba = draw(size);
  const n = 4; // bytes per pixel
  const stride = size * n + 1;
  const rows = Buffer.alloc(size * stride);
  for (let row = 0; row < size; row++) {
    for (let col = 0; col < size; col++) {
      for (let k = 0; k < n; k++) rows[row * stride + 1 + col * n + k] = rgba[(row * size + col) * 4 + k];
    }
  }
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
    const whole = Buffer.alloc(body.length + 8);
    whole.writeUInt32BE(data.length, 0);
    body.copy(whole, 4);
    whole.writeUInt32BE(crc32(body), body.length + 4);
    return whole;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(size, 0);
  head.writeUInt32BE(size, 4);
  head[8] = 8; // bits per channel
  head[9] = 6; // RGBA
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", head), chunk("IDAT", deflateSync(rows, { level: 9 })), chunk("IEND", Buffer.alloc(0))]);
}

// One .ico image as a 32-bit bitmap: header, pixels bottom-up as BGRA, then a 1-bit transparency mask.
function bitmap(size, draw) {
  const rgba = draw(size);
  const maskRow = Math.ceil(size / 32) * 4;
  const head = Buffer.alloc(40);
  head.writeUInt32LE(40, 0);
  head.writeInt32LE(size, 4);
  head.writeInt32LE(size * 2, 8);
  head.writeUInt16LE(1, 12);
  head.writeUInt16LE(32, 14);
  head.writeUInt32LE(size * size * 4 + maskRow * size, 20);
  const colour = Buffer.alloc(size * size * 4);
  const mask = Buffer.alloc(maskRow * size);
  for (let y = 0; y < size; y++) {
    const row = size - 1 - y;
    for (let x = 0; x < size; x++) {
      const s = (y * size + x) * 4;
      const d = (row * size + x) * 4;
      colour[d] = rgba[s + 2];
      colour[d + 1] = rgba[s + 1];
      colour[d + 2] = rgba[s];
      colour[d + 3] = rgba[s + 3];
      if (rgba[s + 3] === 0) mask[row * maskRow + (x >> 3)] |= 0x80 >> (x & 7);
    }
  }
  return Buffer.concat([head, colour, mask]);
}

// 256px is stored as PNG and the rest as bitmaps, which is what Windows tools expect.
function ico(sizes, draw = render) {
  const images = sizes.map((size) => (size >= 256 ? png(size, draw) : bitmap(size, draw)));
  const head = Buffer.alloc(6 + 16 * sizes.length);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(sizes.length, 4);
  let offset = head.length;
  sizes.forEach((size, i) => {
    const e = 6 + 16 * i;
    head[e] = size >= 256 ? 0 : size;
    head[e + 1] = size >= 256 ? 0 : size;
    head.writeUInt16LE(1, e + 4);
    head.writeUInt16LE(32, e + 6);
    head.writeUInt32LE(images[i].length, e + 8);
    head.writeUInt32LE(offset, e + 12);
    offset += images[i].length;
  });
  return Buffer.concat([head, ...images]);
}

// The same drawing as an SVG, for the README and anywhere else that wants a vector.
function svg() {
  const l = LAYOUTS.normal;
  const side = 1024 - l.inset * 2;
  const radius = Math.round(side * 0.25);
  const hairline = `x="${l.inset + 2}" y="${l.inset + 2}" width="${side - 4}" height="${side - 4}" rx="${radius - 2}"`;
  return `<svg width="1024" height="1024" viewBox="0 0 1024 1024" fill="none" xmlns="http://www.w3.org/2000/svg">
  <defs>
    <linearGradient id="slate-bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${hex(TILE[0])}"/><stop offset="1" stop-color="${hex(TILE[1])}"/></linearGradient>
    <linearGradient id="slate-hi" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".16"/><stop offset=".5" stop-color="#fff" stop-opacity="0"/></linearGradient>
    <linearGradient id="slate-mk" gradientUnits="userSpaceOnUse" x1="0" y1="230" x2="0" y2="800"><stop offset="0" stop-color="${hex(COLOUR[0])}"/><stop offset="1" stop-color="${hex(COLOUR[1])}"/></linearGradient>
  </defs>
  <rect x="${l.inset}" y="${l.inset}" width="${side}" height="${side}" rx="${radius}" fill="url(#slate-bg)"/>
  <rect ${hairline} stroke="#fff" stroke-opacity=".07" stroke-width="4"/>
  <rect ${hairline} stroke="url(#slate-hi)" stroke-width="4"/>
  <g transform="translate(512 512) scale(${l.scale}) translate(-512 -512)">
    ${l.mark.map(([shape, white]) => shape.svg(white ? hex(WHITE) : "url(#slate-mk)")).join("\n    ")}
  </g>
</svg>
`;
}

writeFileSync(at("platforms/windows/res/slate.ico"), ico([16, 20, 24, 32, 40, 48, 64, 256]));
writeFileSync(at("platforms/windows/res/file.ico"), ico([16, 20, 24, 32, 40, 48, 64, 256], lightPage));
writeFileSync(at("platforms/windows/res/file-dark.ico"), ico([16, 20, 24, 32, 40, 48, 64, 256], darkPage));
writeFileSync(at("assets/icon.png"), png(256));
// PREVIEW=<folder> also writes the file icon as PNGs there, to look at.
if (process.env.PREVIEW) for (const size of [16, 24, 32, 48, 256]) {
    writeFileSync(`${process.env.PREVIEW}/file-${size}.png`, png(size, lightPage));
    writeFileSync(`${process.env.PREVIEW}/file-dark-${size}.png`, png(size, darkPage));
  }
writeFileSync(at("assets/icon.svg"), svg());
console.log("wrote platforms/windows/res/slate.ico, platforms/windows/res/file.ico, file-dark.ico, assets/icon.png, assets/icon.svg");
