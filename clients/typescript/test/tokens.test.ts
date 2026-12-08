import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const css = readFileSync(new URL("../web/tokens.css", import.meta.url), "utf8");

function block(selector: string): Map<string, string> {
  const start = css.indexOf(`${selector} {`);
  if (start < 0) throw new Error(`missing ${selector}`);
  const body = css.slice(css.indexOf("{", start) + 1, css.indexOf("\n}", start));
  return new Map([...body.matchAll(/^\s*(--[\w-]+):\s*([^;]+);/gm)].map((m) => [m[1]!, m[2]!.trim()]));
}

const light = block(":root");
const dark = new Map([...light, ...block(':root[data-theme="dark"]')]);

function luminance(hex: string): number {
  const channel = (i: number) => {
    const v = parseInt(hex.slice(1 + i * 2, 3 + i * 2), 16) / 255;
    return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(0) + 0.7152 * channel(1) + 0.0722 * channel(2);
}

function contrast(a: string, b: string): number {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x! + 0.05) / (y! + 0.05);
}

const surfaces = ["--bg", "--rail", "--surface", "--band", "--row-selected", "--user-bg", "--work-bg", "--panel", "--tab-on", "--hover"];
const texts = ["--fg", "--muted", "--faint", "--accent", "--success", "--warn", "--danger"];

for (const [name, tokens] of [["light", light], ["dark", dark]] as const) {
  test(`${name}: text and semantic colours reach 4.5:1 on every surface`, () => {
    const bad: string[] = [];
    for (const surface of surfaces) for (const text of texts) {
      const ratio = contrast(tokens.get(text)!, tokens.get(surface)!);
      if (ratio < 4.5) bad.push(`${text} on ${surface} = ${ratio.toFixed(2)}`);
    }
    expect(bad).toEqual([]);
  });
}

/** Text tokens that sit on a fixed set of surfaces: the rail rows, the Work band, headings and chips. */
const pairs: [string[], string[]][] = [
  [["--project-title", "--project-session", "--project-meta"], ["--rail", "--surface", "--hover", "--row-selected"]],
  [["--work-title", "--work-meta", "--workflow-done"], ["--work-bg"]],
  [["--heading"], ["--bg", "--rail", "--panel"]],
  [["--project-completion"], ["--rail", "--surface"]],
  [["--on-accent"], ["--accent"]],
];

for (const [name, tokens] of [["light", light], ["dark", dark]] as const) {
  test(`${name}: rail, Work, heading and chip text reach 4.5:1 on their surfaces`, () => {
    const bad: string[] = [];
    for (const [fronts, backs] of pairs) for (const front of fronts) for (const back of backs) {
      const ratio = contrast(tokens.get(front)!, tokens.get(back)!);
      if (ratio < 4.5) bad.push(`${front} on ${back} = ${ratio.toFixed(2)}`);
    }
    expect(bad).toEqual([]);
  });
}

test("the type scale has exactly four sizes", () => {
  expect([light.get("--fs-xs"), light.get("--fs"), light.get("--fs-m"), light.get("--fs-l")]).toEqual(["12px", "13px", "15px", "18px"]);
});

test("a completed session bar uses the terminal's completion colour, not the success green", () => {
  // crates/atman-tui/src/project_sidebar.rs draws Completed with project_completed_fg.
  expect(light.get("--session-completed")).toBe("var(--project-completion)");
  expect(light.get("--project-completion")).toBe("#8f38b9");
  expect(dark.get("--project-completion")).toBe("#cf8bff");
});

for (const [name, tokens] of [["light", light], ["dark", dark]] as const) {
  test(`${name}: diff text reaches 4.5:1 on its own tint`, () => {
    for (const side of ["add", "remove"] as const)
      expect(contrast(tokens.get(`--diff-${side}-fg`)!, tokens.get(`--diff-${side}-bg`)!)).toBeGreaterThanOrEqual(4.5);
  });
}

// The dark page, rail, panels, user block, hover, lines and body text are neutral greys: no blue or purple cast.
const neutralDark = ["--bg", "--rail", "--surface", "--band", "--row-selected", "--user-bg", "--work-bg", "--panel", "--gap", "--hover",
  "--work-hover", "--code-bg", "--fg", "--muted", "--faint", "--work-title", "--work-meta", "--project-title", "--project-session",
  "--project-meta", "--line", "--work-rail", "--console-border", "--on-accent"];

test("dark: surfaces, lines and text are neutral greys", () => {
  const tinted = neutralDark.filter((name) => {
    const hex = dark.get(name)!;
    const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
    return Math.max(r!, g!, b!) - Math.min(r!, g!, b!) > 2;
  });
  expect(tinted).toEqual([]);
});

test("dark: each layer is a visible step from the page, and the page is lighter than the rail", () => {
  const level = (name: string) => luminance(dark.get(name)!);
  expect(level("--bg")).toBeGreaterThan(level("--rail"));
  for (const name of ["--rail", "--surface", "--band", "--user-bg", "--work-bg", "--panel", "--hover", "--row-selected"])
    expect(Math.abs(level(name) - level("--bg"))).toBeGreaterThan(0.002);
});

// The dark tokens left out of the neutral list are tinted on purpose or carry alpha. None may drift into blue or purple.
const hue = (hex: string): { spread: number; hue: number } => {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255) as [number, number, number];
  const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min;
  if (d === 0) return { spread: 0, hue: 0 };
  const h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return { spread: Math.round(d * 255), hue: (h * 60 + 360) % 360 };
};

test("dark: --scrim is a neutral black, and the tinted tokens (--tab-on teal, diff green and red) stay out of the blue and purple hues", () => {
  expect(hue(dark.get("--scrim")!).spread).toBeLessThanOrEqual(2);
  for (const name of ["--tab-on", "--diff-add-bg", "--diff-remove-bg"]) {
    const { spread, hue: h } = hue(dark.get(name)!);
    expect(spread).toBeLessThanOrEqual(40);
    // Blue to purple is 220 to 320 degrees; teal is about 190, green about 150, the red tint about 345.
    if (spread > 2) expect(h < 220 || h > 320).toBe(true);
  }
});
