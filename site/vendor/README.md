# Vendored files

| File | What | Version | License |
|---|---|---|---|
| `three.module.min.js` | [three.js](https://threejs.org), used by `../scene.js` for the 3D memory tour | 0.187.0 | MIT (header kept in the file) |

The site loads it from here, never from a CDN, and only when the 3D section is about to scroll into view.

To update: download the `three` package from npm, then

```
npx esbuild package/build/three.module.js --bundle --minify --format=esm --legal-comments=inline --outfile=site/vendor/three.module.min.js
```
