// List the public pages for search engines, then store compressed copies of the built files,
// so the server never compresses on request.
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

// Matches `slug` in src/search.tsx. The server puts its own address in place of SITE.
const slug = (name, code) => `${name.toLowerCase().replace(/[^a-z0-9]+/g, "-")}-${code.toLowerCase()}`;
const popular = JSON.parse(readFileSync("src/popular.json", "utf8"));
const pages = ["/", "/search", ...popular.map(([from, a, to, b]) => `/trains/${slug(a, from)}/${slug(b, to)}`)];
writeFileSync("dist/sitemap.xml", `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
${pages.map(page => `  <url><loc>SITE${page}</loc></url>`).join("\n")}
</urlset>
`);

for (const name of readdirSync("dist", { recursive: true })) {
  if (!/\.(js|css|svg|html)$/.test(name)) continue;
  const file = `dist/${name}`, body = readFileSync(file);
  writeFileSync(`${file}.gz`, gzipSync(body, { level: 9 }));
  writeFileSync(`${file}.br`, brotliCompressSync(body, { params: { [constants.BROTLI_PARAM_SIZE_HINT]: body.length } }));
}
