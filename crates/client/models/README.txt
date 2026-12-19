Local captions (speech-to-text in the tab) need a speech model that is too large for the
repository: a quantized Whisper "tiny" (multilingual) in GGUF, about 40 MB.

  make captions-model

downloads it here as whisper-tiny.gguf. A build made afterwards serves it at ./models/whisper-tiny.gguf, and members
can turn captions on with one click. Without it, the site still works: each member who
wants captions picks the model file from their own disk.

Hosts with a per-file limit under 40 MB (Cloudflare Workers assets: 25 MiB) can use the
smaller model-tiny-q40.gguf (23 MB) under the same name.
