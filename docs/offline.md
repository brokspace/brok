# Installing without internet access

For a machine that cannot reach the internet: download on a connected machine, copy the files, and check
them on the other side. After this, search, answers from a local model and the editor extension work with no
network.

The commands are for Linux x86_64. For another platform take its release files; the paths on macOS and
Windows are noted, and those platforms were not tried.

**Needed on the offline machine:** Git, a local model server such as [Ollama](https://ollama.com) installed
the way its own documentation describes, and VS Code (or a fork) if you want the extension.

## 1. On a connected machine

Needs `curl`, the [GitHub CLI](https://cli.github.com) (`gh`) and Ollama.

```sh
mkdir -p bundle/bin bundle/models/qwen3-embedding-0.6b && cd bundle

# brok and brok-agent, each with its checksum
(cd bin && for repo in brok brok-agent; do
  gh release download --repo brokspace/$repo --pattern "$repo-linux-x86_64" --pattern "$repo-linux-x86_64.sha256"
done)

# Build provenance of both programs, and what is needed to check it offline
for repo in brok brok-agent; do
  gh attestation download bin/$repo-linux-x86_64 --repo brokspace/$repo
  mv sha256:*.jsonl $repo.attestation.jsonl
done
gh attestation trusted-root > trusted_root.jsonl
cp "$(command -v gh)" bin/            # only if the offline machine has no gh (same platform)

# The opt-in multilingual search model (about 625 MB, `brok init --model qwen3-embedding-0.6b`), pinned and checked like `brok model download` does
base=https://huggingface.co/onnx-community/Qwen3-Embedding-0.6B-ONNX/resolve/c25a394dd583836952667c12f008335071b3f43d
curl -fL -o models/qwen3-embedding-0.6b/tokenizer.json $base/tokenizer.json
curl -fL -o models/qwen3-embedding-0.6b/model_int8.onnx $base/onnx/model_int8.onnx
(cd models/qwen3-embedding-0.6b && sha256sum -c <<'SUMS'
def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a  tokenizer.json
6d0ea863f78b4a84afa3c7fcba1ec341572b5e28121aef77b7092b1dfdf679c7  model_int8.onnx
SUMS
)
# The default English model (about 140 MB), if you keep `nomic-embed-text-v1.5`:
# base=https://huggingface.co/nomic-ai/nomic-embed-text-v1.5/resolve/e9b6763023c676ca8431644204f50c2b100d9aab
# files tokenizer.json and onnx/model_quantized.onnx into models/nomic-embed-text-v1.5/

# A language model: pick one for the offline machine (docs/local-llm.md)
ollama pull qwen2.5-coder:7b
cp -r ~/.ollama/models ollama-models  # macOS: ~/.ollama/models, Windows: %USERPROFILE%\.ollama\models

# The editor extension
gh release download --repo brokspace/vscode --pattern '*.vsix'
```

Copy the `bundle` folder to the offline machine.

## 2. On the offline machine

Check the files first:

```sh
cd bundle/bin
for f in brok-linux-x86_64 brok-agent-linux-x86_64; do
  echo "$(cat $f.sha256)  $f" | sha256sum -c       # macOS: shasum -a 256 -c
done
for repo in brok brok-agent; do
  gh attestation verify $repo-linux-x86_64 --repo brokspace/$repo \
    --bundle ../$repo.attestation.jsonl --custom-trusted-root ../trusted_root.jsonl && echo "$repo verified"
done
cd ..
```

`gh` may print nothing when the output is not a terminal: the exit code says whether it verified.

What can be checked: `brok` and `brok-agent` (0.6.0 and newer) have a checksum and a build attestation.
The extension file has neither: get it from the release page over HTTPS.

Then install:

```sh
mkdir -p ~/.local/bin ~/.cache/brokspace
install -m 755 bin/brok-linux-x86_64 ~/.local/bin/brok
install -m 755 bin/brok-agent-linux-x86_64 ~/.local/bin/brok-agent   # next to brok
cp -r models ~/.cache/brokspace/        # macOS: ~/Library/Caches/brokspace, Windows: %LOCALAPPDATA%\brokspace
mkdir -p ~/.ollama && cp -r ollama-models/. ~/.ollama/models/        # then start Ollama
code --install-extension brokspace-*.vsix
```

Make sure `~/.local/bin` is on your `PATH`, then:

```sh
cd your-project
brok init            # finds the copied search model, the agent and Ollama's model
brok doctor
brok search "how does X work"
brok ask "what does this project do?"
```

## What does not work offline

- `brok upgrade`, the extension's **Install brok** download and extension updates: repeat this guide with
  newer files.
- Git links and Git members of a Meta Workspace, and shards installed from a URL: use folders you copied.
- Hosted model providers.

## How this was checked

With brok 0.14.1, brok-agent 0.5.3 and extension 0.6.3 on 2026-12-01: checksums, the attestation (and that a
changed file fails it), `brok init`, search, a question answered by a small Ollama model and `brok doctor`
in a Linux container without a network (it had Ollama installed, and no Git, which `brok doctor` reports);
the extension installed from its file with networking turned off. The attestation of brok-agent 0.6.0 was
checked with a downloaded bundle and trusted root.
