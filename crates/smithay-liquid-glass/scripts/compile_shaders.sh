#!/usr/bin/env bash
# Optional manual SPIR-V compilation helper (normally handled automatically by build.rs via shaderc/glslc).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/shaders/spv"
mkdir -p "${OUT_DIR}"

if ! command -v glslc >/dev/null 2>&1; then
  echo "Error: glslc not found. Install shaderc / Vulkan SDK or glslang-tools." >&2
  exit 1
fi

for src in \
  "${ROOT_DIR}/shaders/downsample13tap.comp" \
  "${ROOT_DIR}/shaders/liquid_glass.vert" \
  "${ROOT_DIR}/shaders/liquid_glass.frag" \
  "${ROOT_DIR}/shaders/wave_sweep.vert" \
  "${ROOT_DIR}/shaders/wave_sweep.frag" \
  "${ROOT_DIR}/shaders/wave_particles.vert" \
  "${ROOT_DIR}/shaders/wave_particles.frag"
do
  name="$(basename "${src}")"
  echo "Compiling ${name} -> ${name}.spv"
  glslc --target-env=vulkan1.3 -O "${src}" -o "${OUT_DIR}/${name}.spv"
done

echo "Done. Compiled 7 SPIR-V files into ${OUT_DIR}"
