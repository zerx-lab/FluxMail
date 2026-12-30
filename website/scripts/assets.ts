// Derives the website's images from the app's own artwork in /assets.
import { cp, mkdir } from "node:fs/promises";
import sharp from "sharp";
import { en } from "../src/content/en";
import { platformLine } from "../src/content/site";
import { zh } from "../src/content/zh";

const assets = new URL("../../assets/", import.meta.url).pathname;
const out = new URL("../public/", import.meta.url).pathname;

const providers = [
  "aliyun",
  "fastmail",
  "foxmail",
  "gmail",
  "icloud",
  "netease",
  "outlook",
  "qq",
  "sina",
  "sohu",
  "yahoo",
];

await mkdir(`${out}providers`, { recursive: true });
await Promise.all([
  cp(`${assets}icon/mark.svg`, `${out}logo.svg`),
  ...providers.map((name) => cp(`${assets}providers/${name}.svg`, `${out}providers/${name}.svg`)),
]);

const icon = sharp(`${assets}icon/square.png`);
await Promise.all([
  icon
    .clone()
    .resize(180)
    .flatten({ background: "#2F52DB" })
    .png()
    .toFile(`${out}apple-touch-icon.png`),
  icon.clone().resize(512).png({ palette: true }).toFile(`${out}icon-512.png`),
]);

const dots = Array.from({ length: 420 }, (_, i) => {
  // Six streams bending from the right edge towards the icon.
  const t = ((i * 0.618034) % 1) ** 0.8;
  const lane = (i % 6) - 2.5;
  const wobble = Math.sin(i * 12.9898) * 26 * Math.sin(t * Math.PI);
  const x = 1200 - t * 330;
  const y = 315 + lane * 104 * (1 - t) ** 1.6 + wobble;
  return `<circle cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="${(1.2 + ((i * 7) % 5) * 0.45).toFixed(2)}" fill="#2563EB" opacity="${(0.25 + t * 0.6).toFixed(2)}"/>`;
}).join("");

const logo = await icon.clone().resize(250).png().toBuffer();
await Promise.all(
  Object.entries({ zh, en }).map(([locale, { home }]) => {
    const { headline } = home;
    const card = `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630">
  <rect width="1200" height="630" fill="#F7F8FA"/>${dots}
  <g font-family="PingFang SC, Hiragino Sans GB, Noto Sans CJK SC, sans-serif">
    <text x="80" y="150" font-size="34" font-weight="600" fill="#17181C">FluxMail</text>
    <text x="76" y="318" font-size="86" font-weight="600" fill="#17181C">${headline[0]}</text>
    <text x="76" y="426" font-size="86" font-weight="600" fill="#17181C">${headline[1]}</text>
    <text x="80" y="520" font-size="28" fill="#5B5F69">${platformLine}</text>
  </g>
</svg>`;
    return sharp(Buffer.from(card))
      .composite([{ input: logo, left: 745, top: 190 }])
      .png({ palette: true })
      .toFile(`${out}og-${locale}.png`);
  }),
);
