import { writeFileSync } from "node:fs";

// Repack with node welcome-patches.mjs. Dots leave the original PNG untouched.
// Two ripples travel in opposite directions, overlapping only on the middle hold.
const day = {
  palette: { w: "ffefaa", a: "f9b184", b: "d7998d", g: "242338", s: "e78c7c" },
  upper: "a.........w.",
  lower: "w.....b.....",
};
const night = {
  palette: { w: "c0a0c7", a: "85678b", b: "dba0a7", g: "10172d", s: "7b69a5", "*": "fff2d6" },
  upper: "awwwwwwwww..",
  lower: "....wwwwwwwb",
};

const lift = [
  "........",
  "....#...",
  "..##Y##.",
  ".#YY.YY#",
  "........",
  "#Y......",
  "#.....#g",
  "........",
  "........",
  ".....#g.",
  "....#g..",
];
const peak = [
  "....#...",
  "..##Y##.",
  ".#YYYYY#",
  ".#YY.YY#",
  "#Y......",
  "#Y....#g",
  "#.....#g",
  ".....#g.",
  "....#gg.",
  "....#g..",
  "....#g..",
];
const flick = [
  ".ss.",
  "####",
  ".oO#",
  ".O#.",
];
const star = [
  ".*.",
  ".w.",
  ".*.",
  "...",
  "w*w",
  "...",
];

for (const [name, scene] of Object.entries({ day, night })) {
  const colors = { "#": "302134", Y: "ffe293", o: "f99b37", O: "d66128", ...scene.palette };
  const { upper, lower } = scene;
  const second = name === "night" ? [lower, ""] : ["", lower];
  const rows = [
    upper, "", "",
    upper, ...second,
    "", ...second,
    ...lift, ...peak, ...flick,
    ...(name === "night" ? star : []),
  ];
  const pixels = Array.from(rows.map(row => row.padEnd(12, ".")).join(""), pixel => {
    if (pixel === ".") return "00000000";
    if (!colors[pixel]) throw new Error("Missing swatch " + pixel);
    return colors[pixel] + "ff";
  });
  const data = Buffer.from(pixels.join(""), "hex").toString("base64");
  writeFileSync(new URL(`welcome-${name}.rgba.b64`, import.meta.url), data);
}
