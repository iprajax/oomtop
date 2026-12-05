# Vendored files

| File | What | Version | License |
|---|---|---|---|
| `d3.min.js` | [d3](https://d3js.org) modules used by `../scene.js` for the memory tour: d3-selection 3.0.1, d3-transition 3.0.2, d3-scale 4.0.3, d3-ease 3.0.2, d3-interpolate 3.0.2 (with their dependencies) | see left | ISC; d3-ease BSD-3-Clause (Copyright 2010-2021 Mike Bostock) |

The site loads it from here, never from a CDN, and only when the memory section is about to scroll into view.
It replaced three.js in December 2026: the tour is an isometric SVG now (19 KB gzipped instead of 750 KB, no
WebGL, no frames drawn while idle).

To update: `npm install d3-selection d3-transition d3-scale d3-ease d3-interpolate esbuild` in a scratch folder,
then bundle this entry file:

```js
export { select, selectAll } from "d3-selection";
import "d3-transition";
export { transition } from "d3-transition";
export { scaleLinear } from "d3-scale";
export { easeCubicOut, easeCubicInOut } from "d3-ease";
export { interpolate } from "d3-interpolate";
```

```
npx esbuild entry.mjs --bundle --minify --format=esm --legal-comments=inline --outfile=site/vendor/d3.min.js
```
