# Baking Mate Engine's clips

`BakeClips.cs` is a Unity editor script, run once. It plays Mate Engine's idle, dragging and sitting clips on `asset/keqing.vrm` through Unity's Animator, and writes each clip's bone rotations to `asset/clips/<name>.json`. It also dumps Unity's humanoid muscle tables to `tools/bake_clips/out/humanoid.json`, for a later Rust converter. `mate` itself never needs Unity.

The clips come from `~/references/mateengine`, the Unity project of Mate Engine. Its animation assets are not licensed for commercial use, and the baked files carry that.

## Install

```sh
paru -S unity-cli-bin        # Unity's standalone CLI, as /usr/bin/unity
unity auth login             # browser sign-in, once
unity license activate       # free Personal licence; `unity license` lists what is active
unity install 6000.2.6f2     # the editor Mate Engine's project uses
unity editors -i             # shows the editor's path
```

## Bake

```sh
cp tools/bake_clips/BakeClips.cs ~/references/mateengine/Assets/Editor/
<editor path> -batchmode -nographics -quit \
  -projectPath ~/references/mateengine \
  -executeMethod BakeClips.Run -logFile - \
  -vrm "$PWD/asset/keqing.vrm" -out "$PWD"
```

The first run imports the whole project (1.8 GB) before the script runs. The script exits non-zero on any failure. In the editor's window, the menu item `Mate > Bake clips and tables` does the same.

What it does:

- It loads the model with UniVRM's runtime loader as VRM 0.x, not as an imported asset (the project has two `.vrm` importers, one of which migrates to VRM 1.0).
- It reads the clip list from `AvatarAnimatorControllerV2 1.controller`, the controller Mate Engine's main scene uses: the 19 distinct clips of the female `IdleIndex` blend tree, then `PET_DRAGGING`, then `PET_SIT_01` and `PET_SIT_02` from the `WindowSit` state (its `PET_SIT_05` lies down, so it is left out).
- It plays each clip through a `PlayableGraph` with root motion and foot IK off, as Mate Engine does, so the clips' root settings apply (body re-centred; `PET_DRAGGING` turned −25°). It samples at 30 per second.
- It names each clip without `PET_`, the idles numbered `01` to `19`: `PET_IDLE` is `IDLE_01`, `PET_IDLE_2` to `PET_IDLE_15` keep their numbers (`IDLE_02` to `IDLE_15`), and `PET_IDLE_UPDATE2_01` to `04` are `IDLE_16` to `IDLE_19`.
- It writes Unity-space values with every bone's T-pose world position. `mate` finds the axis mapping from those, so no handedness is assumed.

## Uninstall

```sh
unity license return
rm -rf ~/Unity/Hub/Editor/6000.2.6f2
unity auth logout
unity self-uninstall -y
paru -Rns unity-cli-bin
cd ~/references/mateengine && rm -rf Library Logs Temp obj UserSettings/Layouts Assets/Editor/BakeClips.cs Assets/Editor/BakeClips.cs.meta
```
