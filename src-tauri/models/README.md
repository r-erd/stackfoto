# Bundled rotation classifier

`image-orientation-small-int8.onnx` is the int8 ONNX export of
[`tinylens/image-orientation-small`](https://huggingface.co/tinylens/image-orientation-small)
(revision `dfe36fa8bc66cd6242cde1fc85baba2053c60763`), licensed under Apache-2.0
(see `LICENSE-APACHE-2.0.txt` and the model card).

- SHA-256: `df53b42101d5b9eaf9acbfb88b82aed9ea491118c2f81b981571f971ceb0ee3c`
- Input: `pixel_values`, float32 `[1, 3, 224, 224]`, RGB in `[0, 1]`, letterboxed to
  224×224 (keep aspect ratio, bicubic resize, pad with gray 128/255).
- Output: `probs`, shape `[1, 4]` for classes `[0, 90, 180, 270]`, where class `k`
  means the input image was rotated clockwise by `k` degrees. StackFoto converts
  this to the clockwise correction `(360 - k) % 360` and only applies it when
  Stages 1–2 abstained and the top probability is at least 0.90.
