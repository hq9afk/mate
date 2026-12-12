/*
Bakes Mate Engine's idle, dragging and sitting clips onto a VRM 0.x model, and dumps Unity's humanoid muscle tables.
Run in batch mode (see README.md):
  <editor> -batchmode -nographics -quit -projectPath <mateengine> -executeMethod BakeClips.Run \
    -logFile - -vrm <repo>/asset/keqing.vrm -out <repo>
Writes <out>/asset/clips/<name>.json (`Name`) and <out>/tools/bake_clips/out/humanoid.json.

Clip JSON, all in Unity's world space with the model loaded at the origin, unturned:
  name, fps, frames, length (seconds)
  bones: humanoid bone names (HumanBodyBones) present on the model
  tpose_positions, tpose_rotations: each bone's world position and rotation before any clip plays
  rotations[frame][bone]: D(parent)^-1 * D(bone), where D(x) = world rotation * T-pose world rotation^-1 and
    parent is the nearest humanoid ancestor (identity above the hips): the bone's turn relative to its parent's
  hips[frame]: hips world position minus its T-pose world position
Quaternions are [x, y, z, w].
*/

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using UniGLTF;
using UnityEditor;
using UnityEditor.Animations;
using UnityEngine;
using UnityEngine.Animations;
using UnityEngine.Playables;
using VRM;

public static class BakeClips
{
    const string Controller = "Assets/MATE ENGINE - Animations/AvatarAnimatorControllerV2 1.controller";
    const string DraggingClip = "PET_DRAGGING";
    // The sitting clip, from the `WindowSit` state; its `PET_SIT_01` was dropped and `PET_SIT_05` lies down.
    const string SitState = "WindowSit";
    const string SitClip = "PET_SIT_02";
    const int Fps = 30;
    const int ExpectedIdles = 19;
    static readonly float[] ProbeValues = { -1f, 0.5f, 1f };

    [MenuItem("Mate/Bake clips and tables")]
    static void Menu()
    {
        var vrm = EditorUtility.OpenFilePanel("Model to bake onto", "", "vrm");
        if (string.IsNullOrEmpty(vrm)) return;
        var outDir = EditorUtility.OpenFolderPanel("mate repository", "", "");
        if (string.IsNullOrEmpty(outDir)) return;
        Bake(vrm, outDir);
    }

    public static void Run()
    {
        try
        {
            Bake(Arg("-vrm"), Arg("-out"));
        }
        catch (Exception e)
        {
            Debug.LogError($"BakeClips failed: {e}");
            EditorApplication.Exit(1);
        }
    }

    static string Arg(string name)
    {
        var args = Environment.GetCommandLineArgs();
        var i = Array.IndexOf(args, name);
        if (i < 0 || i + 1 >= args.Length) throw new ArgumentException($"missing {name} <path>");
        return Path.GetFullPath(args[i + 1]);
    }

    static void Bake(string vrmPath, string outDir)
    {
        var clips = FindClips();
        var instance = VrmUtility.LoadAsync(
            vrmPath,
            awaitCaller: new ImmediateCaller(),
            materialGeneratorCallback: x => new BuiltInVrmMaterialDescriptorGenerator(x)
        ).Result;
        try
        {
            var root = instance.gameObject;
            root.transform.SetPositionAndRotation(Vector3.zero, Quaternion.identity);
            var animator = root.GetComponent<Animator>();
            if (animator == null || animator.avatar == null || !animator.avatar.isHuman)
                throw new Exception("the model has no humanoid avatar");
            animator.applyRootMotion = false;
            animator.cullingMode = AnimatorCullingMode.AlwaysAnimate;

            var rig = new Rig(animator);
            var clipDir = Path.Combine(outDir, "asset", "clips");
            Directory.CreateDirectory(clipDir);
            foreach (var clip in clips)
            {
                File.WriteAllText(Path.Combine(clipDir, Name(clip.name) + ".json"), BakeClip(animator, rig, clip));
                Debug.Log($"baked {clip.name} as {Name(clip.name)} ({clip.length:F2} s)");
            }

            var tableDir = Path.Combine(outDir, "tools", "bake_clips", "out");
            Directory.CreateDirectory(tableDir);
            File.WriteAllText(Path.Combine(tableDir, "humanoid.json"), Tables(animator, rig));
            Debug.Log($"wrote {clips.Count} clips to {clipDir} and the muscle tables to {tableDir}");
        }
        finally
        {
            UnityEngine.Object.DestroyImmediate(instance.gameObject);
        }
    }

    /// The female idle blend tree's clips in index order without repeats, then the dragging clip, then the sitting clip.
    static List<AnimationClip> FindClips()
    {
        var controller = AssetDatabase.LoadAssetAtPath<AnimatorController>(Controller)
            ?? throw new Exception($"cannot load {Controller}");
        var trees = new List<BlendTree>();
        foreach (var layer in controller.layers) CollectTrees(layer.stateMachine, trees);
        var idleTree = trees.FirstOrDefault(t => t.name == "Female" && t.blendParameter == "IdleIndex")
            ?? throw new Exception("no Female blend tree on IdleIndex");
        var idles = idleTree.children.OrderBy(c => c.threshold).Select(c => c.motion).OfType<AnimationClip>()
            .Distinct().ToList();
        if (idles.Count != ExpectedIdles)
            throw new Exception($"expected {ExpectedIdles} idle clips, found {idles.Count}: {string.Join(", ", idles.Select(c => c.name))}");
        var dragging = trees.SelectMany(t => t.children).Select(c => c.motion).OfType<AnimationClip>()
            .FirstOrDefault(c => c.name == DraggingClip) ?? throw new Exception($"no {DraggingClip} in {Controller}");
        idles.Add(dragging);

        var states = new List<AnimatorState>();
        foreach (var layer in controller.layers) CollectStates(layer.stateMachine, states);
        var sit = states.FirstOrDefault(s => s.name == SitState) ?? throw new Exception($"no {SitState} state in {Controller}");
        var sitTrees = new List<BlendTree>();
        CollectTrees(sit.motion as BlendTree, sitTrees);
        var sitMotions = sitTrees.SelectMany(t => t.children).Select(c => c.motion).Append(sit.motion).OfType<AnimationClip>().ToList();
        idles.Add(sitMotions.FirstOrDefault(c => c.name == SitClip) ?? throw new Exception($"no {SitClip} in {SitState}"));
        return idles;
    }

    /// Mate Engine's clip name without `PET_`, the idles numbered 01 to 19 (`PET_IDLE` is 01, `PET_IDLE_UPDATE2_0k` 15 + k), the sit `SIT`.
    static string Name(string clip)
    {
        const string idle = "PET_IDLE_", update = "PET_IDLE_UPDATE2_";
        if (clip == SitClip) return "SIT";
        if (clip == "PET_IDLE") return "IDLE_01";
        if (clip.StartsWith(update)) return $"IDLE_{15 + int.Parse(clip.Substring(update.Length), CultureInfo.InvariantCulture):D2}";
        if (clip.StartsWith(idle)) return $"IDLE_{int.Parse(clip.Substring(idle.Length), CultureInfo.InvariantCulture):D2}";
        return clip.StartsWith("PET_") ? clip.Substring(4) : clip;
    }

    static void CollectStates(AnimatorStateMachine machine, List<AnimatorState> states)
    {
        states.AddRange(machine.states.Select(s => s.state));
        foreach (var m in machine.stateMachines) CollectStates(m.stateMachine, states);
    }

    static void CollectTrees(AnimatorStateMachine machine, List<BlendTree> trees)
    {
        foreach (var s in machine.states) CollectTrees(s.state.motion as BlendTree, trees);
        foreach (var m in machine.stateMachines) CollectTrees(m.stateMachine, trees);
    }

    static void CollectTrees(BlendTree tree, List<BlendTree> trees)
    {
        if (tree == null || trees.Contains(tree)) return;
        trees.Add(tree);
        foreach (var c in tree.children) CollectTrees(c.motion as BlendTree, trees);
    }

    /// The model's humanoid bones, their nearest humanoid ancestors, and their T-pose.
    sealed class Rig
    {
        public readonly List<HumanBodyBones> Bones = new();
        public readonly List<Transform> Transforms = new();
        public readonly List<int> Parents = new();
        public readonly List<Vector3> TPosePositions = new();
        public readonly List<Quaternion> TPoseRotations = new();
        public readonly List<Quaternion> TPoseLocal = new();
        public readonly List<Vector3> TPoseLocalPositions = new();

        public Rig(Animator animator)
        {
            for (var b = HumanBodyBones.Hips; b < HumanBodyBones.LastBone; b++)
            {
                var t = animator.GetBoneTransform(b);
                if (t == null) continue;
                Bones.Add(b);
                Transforms.Add(t);
                TPosePositions.Add(t.position);
                TPoseRotations.Add(t.rotation);
                TPoseLocal.Add(t.localRotation);
                TPoseLocalPositions.Add(t.localPosition);
            }
            foreach (var t in Transforms)
            {
                var p = t.parent;
                while (p != null && !Transforms.Contains(p)) p = p.parent;
                Parents.Add(p == null ? -1 : Transforms.IndexOf(p));
            }
        }

        /// Back to the T-pose, which the next clip's deltas are taken against.
        public void Restore()
        {
            for (var i = 0; i < Transforms.Count; i++)
                Transforms[i].SetLocalPositionAndRotation(TPoseLocalPositions[i], TPoseLocal[i]);
        }
    }

    static string BakeClip(Animator animator, Rig rig, AnimationClip clip)
    {
        var frames = Math.Max(1, Mathf.RoundToInt(clip.length * Fps));
        var graph = PlayableGraph.Create("BakeClips");
        var rotations = new List<Quaternion[]>();
        var hips = new List<Vector3>();
        try
        {
            graph.SetTimeUpdateMode(DirectorUpdateMode.Manual);
            var playable = AnimationClipPlayable.Create(graph, clip);
            playable.SetApplyFootIK(false);
            playable.SetApplyPlayableIK(false);
            AnimationPlayableOutput.Create(graph, "out", animator).SetSourcePlayable(playable);
            var hipsIndex = rig.Bones.IndexOf(HumanBodyBones.Hips);
            for (var f = 0; f < frames; f++)
            {
                playable.SetTime(f / (double)Fps);
                graph.Evaluate();
                var delta = rig.Transforms.Select((t, i) => t.rotation * Quaternion.Inverse(rig.TPoseRotations[i])).ToArray();
                rotations.Add(delta.Select((d, i) =>
                    rig.Parents[i] < 0 ? d : Quaternion.Inverse(delta[rig.Parents[i]]) * d).ToArray());
                hips.Add(rig.Transforms[hipsIndex].position - rig.TPosePositions[hipsIndex]);
            }
        }
        finally
        {
            graph.Destroy();
            rig.Restore();
        }

        var j = new Json();
        j.Open('{');
        j.Key("name").Str(Name(clip.name));
        j.Key("fps").Num(Fps);
        j.Key("frames").Num(frames);
        j.Key("length").Num(clip.length);
        j.Key("bones").List(rig.Bones, (b, w) => w.Str(b.ToString()));
        j.Key("tpose_positions").List(rig.TPosePositions, (p, w) => w.Vec(p), inline: true);
        j.Key("tpose_rotations").List(rig.TPoseRotations, (q, w) => w.Quat(q), inline: true);
        j.Key("hips").List(hips, (p, w) => w.Vec(p), inline: true);
        j.Key("rotations").List(rotations, (frame, w) => w.List(frame, (q, w2) => w2.Quat(q), inline: true));
        j.Close('}');
        return j.ToString();
    }

    /**
    Unity's muscle model: default ranges and bone mapping for every muscle, this avatar's pre- and post-rotations,
    limit signs, limits and twist settings, and single-muscle probes.
    */
    static string Tables(Animator animator, Rig rig)
    {
        var avatar = animator.avatar;
        var desc = avatar.humanDescription;
        var j = new Json();
        j.Open('{');

        j.Key("muscles").List(Enumerable.Range(0, HumanTrait.MuscleCount).ToList(), (m, w) =>
        {
            w.Open('{');
            w.Key("name").Str(HumanTrait.MuscleName[m]);
            w.Key("bone").Num(HumanTrait.BoneFromMuscle(m));
            w.Key("default_min").Num(HumanTrait.GetMuscleDefaultMin(m));
            w.Key("default_max").Num(HumanTrait.GetMuscleDefaultMax(m));
            w.Close('}');
        });

        var internals = new[] { "GetPreRotation", "GetPostRotation", "GetLimitSign" }
            .ToDictionary(n => n, n => typeof(Avatar).GetMethod(n, BindingFlags.NonPublic | BindingFlags.Instance));
        foreach (var missing in internals.Where(kv => kv.Value == null))
            Debug.LogWarning($"Avatar.{missing.Key} not found; its values are null");
        // Internal and undocumented: a changed signature leaves the value null rather than failing the bake.
        object Call(string n, int bone)
        {
            try { return internals[n]?.Invoke(avatar, new object[] { bone }); }
            catch (Exception e) { Debug.LogWarning($"Avatar.{n}({bone}): {e.GetBaseException().Message}"); return null; }
        }

        j.Key("bones").List(Enumerable.Range(0, HumanTrait.BoneCount).ToList(), (b, w) =>
        {
            w.Open('{');
            w.Key("name").Str(HumanTrait.BoneName[b]);
            w.Key("parent").Num(HumanTrait.GetParentBone(b));
            w.Key("required").Bool(HumanTrait.RequiredBone(b));
            w.Key("muscles").List(new List<int> { 0, 1, 2 }, (dof, w2) => w2.Num(HumanTrait.MuscleFromBone(b, dof)), inline: true);
            var present = b < (int)HumanBodyBones.LastBone && rig.Bones.Contains((HumanBodyBones)b);
            w.Key("present").Bool(present);
            if (present)
            {
                var i = rig.Bones.IndexOf((HumanBodyBones)b);
                w.Key("tpose_local").Quat(rig.TPoseLocal[i]);
                w.Key("pre").Any(Call("GetPreRotation", b));
                w.Key("post").Any(Call("GetPostRotation", b));
                w.Key("sign").Any(Call("GetLimitSign", b));
                var limit = desc.human.FirstOrDefault(h => h.humanName == HumanTrait.BoneName[b]).limit;
                w.Key("limit_default").Bool(limit.useDefaultValues);
                w.Key("limit_min").Vec(limit.min);
                w.Key("limit_max").Vec(limit.max);
                w.Key("limit_center").Vec(limit.center);
                w.Key("axis_length").Num(limit.axisLength);
            }
            w.Close('}');
        });

        j.Key("twist").Open('{');
        j.Key("upper_arm").Num(desc.upperArmTwist);
        j.Key("lower_arm").Num(desc.lowerArmTwist);
        j.Key("upper_leg").Num(desc.upperLegTwist);
        j.Key("lower_leg").Num(desc.lowerLegTwist);
        j.Key("arm_stretch").Num(desc.armStretch);
        j.Key("leg_stretch").Num(desc.legStretch);
        j.Key("feet_spacing").Num(desc.feetSpacing);
        j.Key("translation_dof").Bool(desc.hasTranslationDoF);
        j.Close('}');

        // Probes: every muscle at a few values with the rest at 0, and the local rotation each leaves on every bone.
        j.Key("probe_bones").List(rig.Bones, (b, w) => w.Str(b.ToString()));
        var handler = new HumanPoseHandler(avatar, animator.transform);
        var pose = new HumanPose();
        handler.GetHumanPose(ref pose);
        var probes = new List<(int muscle, float value, Quaternion[] local)>();
        try
        {
            for (var m = -1; m < HumanTrait.MuscleCount; m++)
            {
                foreach (var v in m < 0 ? new[] { 0f } : ProbeValues)
                {
                    pose.muscles = new float[HumanTrait.MuscleCount];
                    if (m >= 0) pose.muscles[m] = v;
                    handler.SetHumanPose(ref pose);
                    probes.Add((m, v, rig.Transforms.Select(t => t.localRotation).ToArray()));
                }
            }
        }
        finally
        {
            handler.Dispose();
            rig.Restore();
        }
        j.Key("probes").List(probes, (p, w) =>
        {
            w.Open('{');
            w.Key("muscle").Num(p.muscle);
            w.Key("value").Num(p.value);
            w.Key("local").List(p.local, (q, w2) => w2.Quat(q), inline: true);
            w.Close('}');
        });

        j.Close('}');
        return j.ToString();
    }

    /**
    Just enough JSON writing (Unity's JsonUtility can't write nested arrays), laid out to read in an editor:
    objects and lists one item per line, indented two spaces a level; numbers, vectors, quaternions and lists marked
    inline on one line.
    */
    sealed class Json
    {
        readonly StringBuilder sb = new();
        // Per open container: whether it has an item yet, and whether it is written on one line.
        readonly Stack<(bool items, bool inline)> open = new();
        bool afterKey;

        /**
        Before any key or value: the separator and, in a multi-line container, a new indented line; nothing for a
        key's value.
        */
        void Begin()
        {
            if (afterKey) { afterKey = false; return; }
            if (open.Count == 0) return;
            var (items, inline) = open.Pop();
            if (items) sb.Append(inline ? ", " : ",");
            if (!inline) sb.Append('\n').Append(' ', 2 * (open.Count + 1));
            open.Push((true, inline));
        }

        /// Opens a container; inside one written on one line, everything is.
        public Json Open(char c, bool inline = false)
        {
            Begin();
            sb.Append(c);
            open.Push((false, inline || open.Count > 0 && open.Peek().inline));
            return this;
        }

        public Json Close(char c)
        {
            var (items, inline) = open.Pop();
            if (items && !inline) sb.Append('\n').Append(' ', 2 * open.Count);
            sb.Append(c);
            return this;
        }

        public Json Key(string k) { Begin(); sb.Append('"').Append(k).Append("\": "); afterKey = true; return this; }
        Json Value(string raw) { Begin(); sb.Append(raw); return this; }

        public Json Num(double x) => Value(double.IsFinite(x) ? x.ToString("R", CultureInfo.InvariantCulture) : "null");
        public Json Num(float x) => Num((double)x);
        public Json Num(int x) => Value(x.ToString(CultureInfo.InvariantCulture));
        public Json Bool(bool x) => Value(x ? "true" : "false");
        public Json Str(string s) => Value("\"" + s.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\"");
        public Json Vec(Vector3 v) => Value(string.Format(CultureInfo.InvariantCulture, "[{0:R}, {1:R}, {2:R}]", v.x, v.y, v.z));
        public Json Quat(Quaternion q) =>
            Value(string.Format(CultureInfo.InvariantCulture, "[{0:R}, {1:R}, {2:R}, {3:R}]", q.x, q.y, q.z, q.w));

        public Json Any(object o) => o switch
        {
            Quaternion q => Quat(q),
            Vector3 v => Vec(v),
            null => Value("null"),
            _ => Str(o.ToString()),
        };

        public Json List<T>(IReadOnlyList<T> items, Action<T, Json> write, bool inline = false)
        {
            Open('[', inline);
            foreach (var item in items) write(item, this);
            return Close(']');
        }

        public override string ToString() => sb.ToString() + "\n";
    }
}
