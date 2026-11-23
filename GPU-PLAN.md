# GPU 3D plan: Mali-G52 2EE (Bifrost) on the RK3566

Goal: 3D rendering on the ROCK 3C from Metallium-OS, with a full stack: kernel-side bring-up, MMU and job submission,
and a user-space renderer with a shader compiler. Licence: this repository is GPL-2.0-only, so the code may be ported from Linux
`drivers/gpu/drm/panfrost` (GPL-2.0) and Mesa `src/panfrost` (MIT). List every ported file in `PROVENANCE-ROCK3C.md`.

## Facts (from `boot/rk3566-rock-3c.dtb`, node `gpu@fde60000`)
| item | value |
|---|---|
| compatible | `rockchip,rk3568-mali`, `arm,mali-bifrost` (Mali-G52 2EE, r1) |
| registers | 0xFDE6_0000, 0x4000 bytes |
| interrupts (SPI) | job 40, mmu 41, gpu 39 (the DTB lists 0x28, 0x29, 0x27) |
| power domain | PD_GPU (index 7 in the power-domain list; PMU at 0xFDD9_0000) |
| supply | `vdd_gpu`, PMIC DCDC_REG2 (always-on, boot-on, 0.5-1.35 V range) |
| clocks | `gpu` (CRU core clock) and `bus` (ACLK_GPU_PRE area) |

Unknowns to measure on the board first (as was done for the display, `HARDWARE-NOTES.md`): whether Armbian's U-Boot
leaves PD_GPU on and the clocks ungated, what GPU_ID reads, and the SHADER/TILER/L2 present masks.

## References
- Linux: `panfrost_gpu.c` (reset, power, feature discovery), `panfrost_mmu.c` (address spaces, `io-pgtable-arm` format),
  `panfrost_job.c` (job slots, IRQs, hang reset), `panfrost_regs.h`, `panfrost_issues.h`, `include/uapi/drm/panfrost_drm.h`.
- Mesa: `src/panfrost/genxml` (Bifrost job/descriptor layouts, v7), `src/panfrost/compiler` (Bifrost compiler), `src/panfrost/lib`
  (`pan_desc`, `pan_blend`, tiler/fragment descriptors), `src/panfrost/vulkan` (panvk) and `src/gallium/drivers/panfrost`.
- Not available locally: the Mali TRM is not public; the register and descriptor layouts come from the sources above.
- Fetched copies for this work (not part of the repo): sparse clones in the session scratchpad.

## Phases
1. **Bring-up (board, serial console):** power PD_GPU and ungate clocks (as `display.rs` does for PD_VO); read GPU_ID, the
   present masks and the feature registers; soft reset; power L2, tiler, shader cores; GPU IRQ. Log to `metallium/logs/`.
2. **MMU:** a GPU page-table format (ARM LPAE-like "Mali" format, 4 KiB pages), address space 0..7, TRANSTAB/MEMATTR/COMMAND,
   MMU fault IRQ. The kernel's IOMMU model gives the GPU driver only memory it was granted (as for `gpu.rs`): the GPU task
   gets MMIO, a DMA window for page tables and the job memory, and maps user buffers into the GPU's address space on request.
3. **Job manager:** job slots 0-2, JS_HEAD/AFFINITY/CONFIG/COMMAND_NEXT, job IRQ, done/fail status, timeouts and hang
   recovery (soft stop, hard stop, GPU reset). First proof: a hand-built compute (NULL/WRITE_VALUE) job chain that writes a word.
4. **Renderer primitives (user space):** buffer objects, a tiler heap (with growth on a tiler-OOM fault), framebuffer and
   tile-list descriptors, a fragment job and a vertex/tiler job for a coloured triangle, written into a render target that the
   VOP2 scans out. Descriptors follow Mesa's genxml for v7.
5. **Shader compiler:** Bifrost. Options: port Mesa's compiler (C, large; needs NIR) or write a small one for a defined
   shader language. Decide at this step with the output of phase 4 in hand.
6. **API layer:** a small graphics API on top (the OS has none yet), then optional GLES or Vulkan on a later port of panvk/Mesa.
7. **Integration:** a GPU service with a capability-controlled endpoint (like `GPU_FLUSH`), present path to the console and
   the desktop seam, power management and frequency (devfreq), and tests on QEMU for the parts that do not need the hardware
   (descriptor builders, page-table walker, compiler unit tests on the host).

## Rules
- Every step that touches hardware is checked on the board with the serial console and logged; no claims from QEMU.
- Code goes in `metallium/overlay/`; nothing returns to the general Metallium-OS tree (GPL boundary, see `README.md`).
- Host-testable parts (page-table builder, descriptor packing, compiler) live in a separate crate with `cargo test`.
