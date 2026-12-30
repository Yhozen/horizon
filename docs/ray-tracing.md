# Ray-traced shadows

The sun and the moon cast shadows, traced through the world with the GPU's ray queries. Off by default: with it off nothing here runs, and every pixel is vanilla's.

Turn it on with **Advanced Graphics → Quality → Ray-traced Shadows** and start the game again (the device has to be opened with ray queries), or for one run with `HORIZON_RAY_TRACING=1` (`0` keeps it off whatever the setting says). The log then has `Horizon renderer: ray-traced shadows on`, or says that the GPU has no ray queries.

It needs a GPU and driver with ray queries: on a Mac, Apple silicon with macOS 15 or newer; elsewhere, Vulkan or DirectX 12 with hardware ray tracing. The M1 and M2 run rays on their shader cores; the M3 and later have hardware for them. The browser build has none: WebGPU has no ray queries.

## What it draws

- A surface that the light doesn't reach keeps 45% of its sky light (`SHADOW_SKY`) and all of its block light, through vanilla's lightmap. A surface that it reaches is exactly vanilla's.
- Block faces turned away from the light are in shadow without a ray. Plants and other slanted quads are thin, so both of their sides are lit.
- Leaves, plants, glass and other cut-out blocks are tested texel by texel. Water, stained glass and other translucent blocks cast no shadow and receive them.
- Mobs, vehicles and block entities within 64 blocks cast shadows on terrain, in place of vanilla's round ones, and stand in the terrain's. They don't shade each other or themselves. Particles, name tags and flames cast none, and neither does your own body in first person.
- The moon's shadows are lighter than the sun's. There are none while the two swap at the horizon, in full rain, or outside the Overworld; vanilla's round shadows come back then.
- Shadows have hard edges and fade out at the end of their reach, 8 chunks (`HORIZON_RT_CHUNKS`, 1 to 32).
- A shader pack draws its own shadows: rays rest while one is on.

## How it works

`crates/horizon-client/src/gfx/rays.rs` has the switch, the shaders and the pipelines; `gfx/rays/scene.rs` the acceleration structures; `gfx/rays/query.wgsl` the ray, added to `terrain.wgsl` and `entity.wgsl`.

- **Structures.** Each section in reach has one (BLAS), built from the vertices it is drawn with: opaque quads, which end a ray in the structure itself, then cut-out ones, which the shader tests. One more (TLAS) places them, relative to the camera's chunk column, and is built again when a section changes or the camera enters another column. At most 131,072 quads are built per frame, the nearest first; finished structures are compacted.
- **Faces without sky light are left out**, which is most of the underground. A ray that gets to the sky last crosses a surface open to it, so it is blocked all the same.
- **Entities** have their own structure, built every frame from the vertices the frame draws. A ray that misses the box around them skips it.
- **One ray per pixel.** Solid terrain is drawn as depth first, then in colour where it is the nearest surface.
- `crates/horizon-ray-query` holds one line of unsafe code: wgpu calls ray queries experimental and asks for that opt-in, which `horizon-client` can't give because it forbids unsafe code.

## Cost

An M1, whose rays run on its shader cores, in a forest at render distance 8 and 2560×1440, median of six readings at noon and six in the late afternoon:

| | Frames per second | Per frame |
| --- | --- | --- |
| Off | 548 | 1.8 ms |
| On | 76 | 13.2 ms |

So about 11 ms a frame here. In an open scene with a few mobs it ran at 170 frames per second. Tracing one ray per pixel instead of one per leaf took the forest from 23 to 63 frames per second, and leaving out unlit faces and the entities' box did the rest. With the setting off, the game runs as fast as it did before this was added. GPUs with ray hardware are not measured yet.

## Not done

Soft edges, light that bounces, and reflections. Entities don't shade entities. Not yet run on DirectX 12 or Vulkan: there, only the shaders' translation is tested.
