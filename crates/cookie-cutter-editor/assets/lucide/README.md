# Lucide icons

Official Lucide icon font from `lucide-static` 1.52.0, published by
https://github.com/lucide-icons/lucide (ISC; includes Feather's MIT notice).
The complete upstream license is preserved in LICENSE.

Source: https://registry.npmjs.org/lucide-static/-/lucide-static-1.52.0.tgz
Integrity: sha512-0zZYihAze4ZmUCcyNa9OkWYqn/Y5f9AdTh02AZIxMtP5ravcTTfoSIAnUPBH6ZvKxt+ZW28JB0ldzLRyD82fcw==

`lucide.ttf` is the complete pinned upstream font, retaining its codepoints and
outlines, including the text alignment glyphs. `icons.json` lists the icons used
by the editor. The font is embedded at compile time; no runtime
font installation, filesystem reads, or network access are required.

`icons.rs` maps UI labels to these pinned codepoints. When upgrading Lucide,
update the font, mapping, manifest, and this version together.
