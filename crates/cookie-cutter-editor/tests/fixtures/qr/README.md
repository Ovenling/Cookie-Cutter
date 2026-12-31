These lossless 8-bit grayscale crops come from the QR examples supplied for the
2026-10-05 recognition regression. Surrounding search-page content is cropped
away; the code's original pixels and relevant boundary artwork are preserved.

Readable under an independent ZXing decoder: `small`, `annotated`, `dense`,
`border`, and `label`. `dark-border` is a valid LightBurn merchandise QR whose
dark border needs a second threshold to preserve its finder rings.
`illustration` and `icon` remain undecodable and must not produce false results.
The dense fixture contains a version-25 QR.
