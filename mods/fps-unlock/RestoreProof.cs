using System.Globalization;
using System.Text;
using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     A test switch for the map objects' restore (docs/fps-unlock.md, "Testing"), off unless an environment variable is set:
///     <c>YUTA_FPS_UNLOCK_RESTORE=setters</c> restores through the game's setters only (the old path), <c>=copy</c> through the
///     copy where it can, <c>=check</c> does the copy and the setters from the same placed matrices and compares every world
///     word; <c>YUTA_FPS_UNLOCK_RESTORE_TRACE=&lt;file&gt;</c> writes one line per restored object with the world words after the restore.
/// </summary>
internal sealed class RestoreProof {
    public const int Setters = 1;
    public const int Copy = 2;
    public const int Check = 3;

    private readonly StreamWriter? _file;
    private long _compared;
    private long _words;
    private long _mismatched;
    private long _firstReports;
    private long _lastReport;
    private long _restores;
    private long _moved;

    public int Mode { get; }

    /// <summary>YUTA_FPS_UNLOCK_RESTORE_TIME=1: the time of every restore and place pass is measured (and reported).</summary>
    public bool Timing { get; } = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_RESTORE_TIME") == "1";

    /// <summary>Whether the world words are written to the trace file.</summary>
    public bool Tracing => _file is not null;

    private readonly List<double> _restoreUs = [];
    private readonly List<double> _placeUs = [];
    private long _lastTimeReport;

    /// <summary>One more timed pass (place when <paramref name="place"/>, else restore), in Stopwatch ticks.</summary>
    public void AddTime(bool place, long ticks, ModContext log) {
        (place ? _placeUs : _restoreUs).Add(ticks * 1e6 / System.Diagnostics.Stopwatch.Frequency);
        if (!place || _placeUs.Count - _lastTimeReport < 1000) return;
        _lastTimeReport = _placeUs.Count;
        log.Log($"restore time: {Describe("place", _placeUs)}; {Describe("restore", _restoreUs)}; objects per restore pass {(_restores == 0 ? 0 : _lines / _restores)}");
    }

    private static string Describe(string name, List<double> v) {
        if (v.Count == 0) return name + " none";
        double[] a = [.. v];
        Array.Sort(a);
        return FormattableString.Invariant($"{name} us n={a.Length} mean={a.Average():0.00} median={a[a.Length / 2]:0.00} p90={a[(int)(a.Length * 0.9)]:0.00} sum_ms={a.Sum() / 1000:0.0}");
    }

    private long _lines;

    /// <summary>One more restore pass (one per game update with objects to put back).</summary>
    public void NextRestore() => _restores++;

    private RestoreProof(int mode, StreamWriter? file) {
        Mode = mode;
        _file = file;
    }

    public static RestoreProof? FromEnvironment() {
        string? mode = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_RESTORE");
        string? path = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_RESTORE_TRACE");
        int m = mode switch { "setters" => Setters, "copy" => Copy, "check" => Check, _ => 0 };
        bool timing = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_RESTORE_TIME") == "1";
        if (m == 0 && string.IsNullOrEmpty(path) && !timing) return null;
        if (m == 0) m = Copy;
        StreamWriter? file = null;
        if (!string.IsNullOrEmpty(path)) {
            try {
                file = new StreamWriter(path, append: false) { AutoFlush = true };
                file.WriteLine("ms\tkind\tmap\tid\tpath\ttruth(px,py,pz,ax,ay,az,order)\tworld words (12 per mesh, hex)");
            }
            catch {
                file = null;
            }
        }
        return new RestoreProof(m, file);
    }

    public void Line(double ms, string kind, int map, int id, string path, in ObjectPose truth, uint[]? words) {
        _lines++;
        if (_file is null) return;
        var sb = new StringBuilder(64 + (words?.Length ?? 0) * 9);
        sb.Append(_restores).Append('	').Append(ms.ToString("0.000", CultureInfo.InvariantCulture)).Append('\t').Append(kind).Append('\t').Append(map).Append('\t').Append(id).Append('\t').Append(path).Append('\t');
        sb.Append(truth.HasPosition ? Bits(truth.Position.X) + "," + Bits(truth.Position.Y) + "," + Bits(truth.Position.Z) : "-,-,-").Append(',');
        sb.Append(truth.HasAngles ? Bits(truth.Angles.X) + "," + Bits(truth.Angles.Y) + "," + Bits(truth.Angles.Z) : "-,-,-").Append(',').Append(truth.Order).Append('\t');
        if (words is null) {
            sb.Append("none");
        }
        else {
            for (int i = 0; i < words.Length; i++) {
                if (i > 0) sb.Append(i % 12 == 0 ? '|' : ' ');
                sb.Append(words[i].ToString("x8", CultureInfo.InvariantCulture));
            }
        }
        _file.WriteLine(sb.ToString());
    }

    private static string Bits(float f) => BitConverter.SingleToUInt32Bits(f).ToString("x8", CultureInfo.InvariantCulture);

    public void Compare(string kind, int id, uint[]? placed, uint[]? copy, uint[]? setters, int meshes) {
        _compared++;
        if (copy is null || setters is null || copy.Length != setters.Length) {
            _mismatched++;
            return;
        }
        _words += copy.Length;
        if (placed is not null && placed.Length == copy.Length && !placed.AsSpan().SequenceEqual(copy)) _moved++;
        bool differs = false;
        for (int i = 0; i < copy.Length; i++) {
            if (copy[i] != setters[i]) differs = true;
        }
        if (!differs) return;
        _mismatched++;
        if (_firstReports++ >= 20 || _file is null) return;
        var sb = new StringBuilder(FormattableString.Invariant($"#DIFF {kind} id={id} meshes={meshes} placed/copy/setters per differing word:"));
        for (int i = 0; i < copy.Length; i++) {
            if (copy[i] != setters[i]) sb.Append(CultureInfo.InvariantCulture, $" [m{i / 12}w{i % 12} {(placed is null ? 0 : placed[i]):x8}/{copy[i]:x8}/{setters[i]:x8}]");
        }
        _file.WriteLine(sb.ToString());
    }

    /// <summary>Every 100 compared objects (and the first), one line to the log: the objects and words compared, and how many objects differed.</summary>
    public void Report(ModContext log) {
        if (Mode != Check || _compared == 0 || (_lastReport != 0 && _compared - _lastReport < 100)) return;
        _lastReport = _compared;
        log.Log(FormattableString.Invariant($"restore check: {_compared} objects, {_words} words compared, {_mismatched} objects differ, {_moved} objects where the placed matrices were not the restored ones, {_restores} restore passes"));
    }
}
