// WCAG 2.1 contrast helpers for `contrast.test.tsx`.
//
// The palette is read from the source of `src/index.css` rather than from
// the DOM: JSDOM doesn't run Tailwind's `@theme` directive, and it can't
// compute `oklch()` colours. So the test parses the custom properties out
// of the stylesheet text, resolves `var()` chains, and converts each colour
// to sRGB here.
//
// Reference: https://www.w3.org/WAI/WCAG21/Techniques/general/G18

export type Rgb = [number, number, number];

/** Custom-property name → raw value, as written in the stylesheet. */
export type TokenMap = Record<string, string>;

// ── Stylesheet parsing ──────────────────────────────────────────────────────

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

/** Body of the first `{ … }` block whose prelude matches `prelude`. */
function blockBody(css: string, prelude: RegExp): string {
  const m = prelude.exec(css);
  if (!m) throw new Error(`No block matching ${prelude}`);
  const open = css.indexOf("{", m.index + m[0].length - 1);
  let depth = 0;
  for (let i = open; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}" && --depth === 0) return css.slice(open + 1, i);
  }
  throw new Error(`Unbalanced block after ${prelude}`);
}

/** Custom-property declarations directly inside a block body. */
function declarations(body: string): TokenMap {
  const out: TokenMap = {};
  for (const m of body.matchAll(/(--[\w-]+)\s*:\s*([^;{}]+);/g)) {
    out[m[1]] = m[2].trim();
  }
  return out;
}

/**
 * The default palette (`@theme`) and the palette under
 * `@media (prefers-contrast: more)`, which overrides some `:root` tokens.
 */
export function parsePalettes(css: string): { base: TokenMap; highContrast: TokenMap } {
  const src = stripComments(css);
  const base = declarations(blockBody(src, /@theme\s*\{/));
  const media = blockBody(src, /@media\s*\(prefers-contrast:\s*more\)\s*\{/);
  const overrides = declarations(blockBody(media, /:root\s*\{/));
  return { base, highContrast: { ...base, ...overrides } };
}

/** Follow `var(--x)` references until a literal value remains. */
export function resolveToken(name: string, tokens: TokenMap): string {
  const seen = new Set<string>();
  let current = name;
  for (;;) {
    if (seen.has(current)) throw new Error(`Cyclic var() chain at ${current}`);
    seen.add(current);
    const value = tokens[current];
    if (value === undefined) throw new Error(`Token not found: ${current}`);
    const ref = /^var\(\s*(--[\w-]+)\s*\)$/.exec(value);
    if (!ref) return value;
    current = ref[1];
  }
}

// ── Colour parsing ──────────────────────────────────────────────────────────

function parseHex(hex: string): Rgb {
  const h = hex.slice(1);
  if (h.length === 3) {
    return [0, 1, 2].map((i) => parseInt(h[i] + h[i], 16)) as Rgb;
  }
  if (h.length === 6 || h.length === 8) {
    return [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16)) as Rgb;
  }
  throw new Error(`Cannot parse colour: ${hex}`);
}

/** `rgb(r, g, b)` / `rgb(r g b / a)`; alpha ignored. */
function parseRgb(value: string): Rgb | null {
  const m = /^rgba?\(\s*(\d+)[\s,]+(\d+)[\s,]+(\d+)/.exec(value);
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

function encodeSrgb(linear: number): number {
  const c = Math.min(1, Math.max(0, linear));
  const v = c <= 0.0031308 ? 12.92 * c : 1.055 * Math.pow(c, 1 / 2.4) - 0.055;
  return Math.round(v * 255);
}

/**
 * `oklch(L C H)` → sRGB, clamping out-of-gamut channels (browsers map
 * those slightly differently; the luminance error is negligible here).
 */
function parseOklch(value: string): Rgb | null {
  const m = /^oklch\(\s*([\d.]+)(%?)\s+([\d.]+)\s+([\d.]+)(?:deg)?\s*\)$/.exec(value);
  if (!m) return null;
  const L = Number(m[1]) / (m[2] ? 100 : 1);
  const C = Number(m[3]);
  const h = (Number(m[4]) * Math.PI) / 180;
  const a = C * Math.cos(h);
  const b = C * Math.sin(h);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const mm = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    encodeSrgb(4.0767416621 * l - 3.3077115913 * mm + 0.2309699292 * s),
    encodeSrgb(-1.2684380046 * l + 2.6097574011 * mm - 0.3413193965 * s),
    encodeSrgb(-0.0041960863 * l - 0.7034186147 * mm + 1.707614701 * s),
  ];
}

/** Parse a hex, `rgb()` or `oklch()` colour into sRGB 0..255. */
export function parseColor(value: string): Rgb {
  const v = value.trim();
  if (v.startsWith("#")) return parseHex(v);
  const rgb = parseRgb(v) ?? parseOklch(v);
  if (rgb) return rgb;
  throw new Error(`Unsupported colour format: ${value}`);
}

/** A token's colour as `rgb(r, g, b)`, which JSDOM and axe understand. */
export function tokenRgb(name: string, tokens: TokenMap): string {
  const [r, g, b] = parseColor(resolveToken(name, tokens));
  return `rgb(${r}, ${g}, ${b})`;
}

// ── Contrast ────────────────────────────────────────────────────────────────

function relativeLuminance([r, g, b]: Rgb): number {
  const norm = (c: number) => {
    const x = c / 255;
    return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * norm(r) + 0.7152 * norm(g) + 0.0722 * norm(b);
}

/** WCAG contrast ratio between two colours. Always returns ≥1. */
export function contrastRatio(a: string, b: string): number {
  const la = relativeLuminance(parseColor(a));
  const lb = relativeLuminance(parseColor(b));
  const [light, dark] = la > lb ? [la, lb] : [lb, la];
  return (light + 0.05) / (dark + 0.05);
}

export interface ContrastPair {
  /** Foreground token (CSS custom-property name). */
  fg: string;
  /** Background token. */
  bg: string;
  /** Minimum required ratio (4.5 for normal text, 3.0 for large text / non-text UI). */
  min: number;
  /** Human-readable label. */
  label: string;
}
