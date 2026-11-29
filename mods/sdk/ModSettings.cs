// A mod's settings: settings.toml in the player's folder, from the mod's settings.default.toml.
namespace FfxRust.Modding;

/// <summary>
///     A mod's settings (<see cref="ModContext.Settings" />): <c>settings.toml</c> in the mod's
///     <see cref="ModContext.DataFolder" />, a copy of the mod's <c>settings.default.toml</c> (its comments
///     included) made on its first start. Values are the TOML's as text (<c>"monitor"</c> as <c>monitor</c>,
///     <c>true</c>, <c>120.0</c>), keyed by their dotted name (<c>frames.speed.time_scale</c>); a key
///     <c>settings.toml</c> lacks has the default's value. The subset of TOML read: comments, tables, dotted keys,
///     strings, booleans and numbers.
/// </summary>
public sealed class ModSettings {
    /// <summary>The file a mod ships its defaults in, beside its assembly.</summary>
    public const string Defaults = "settings.default.toml";

    /// <summary>The player's file.</summary>
    public const string File = "settings.toml";

    private ModSettings(string path, Dictionary<string, string> values, List<string> problems) {
        Path = path;
        Values = values;
        Problems = problems;
    }

    /// <summary>The player's <c>settings.toml</c>.</summary>
    public string Path { get; }

    /// <summary>Every value, the defaults' overlaid with the player's.</summary>
    public IReadOnlyDictionary<string, string> Values { get; }

    /// <summary>Lines that could not be read (the line and why); the default's value stands for them.</summary>
    public IReadOnlyList<string> Problems { get; }

    /// <summary>The value of <paramref name="key" />, or null when neither file has it.</summary>
    public string? Get(string key) => Values.TryGetValue(key, out string? v) ? v : null;

    internal static ModSettings Load(ModContext ctx) {
        string path = System.IO.Path.Combine(ctx.DataFolder, File);
        string defaults = System.IO.Path.Combine(ctx.ModFolder, Defaults);
        Dictionary<string, string> values = new(StringComparer.Ordinal);
        List<string> problems = [];
        if (System.IO.File.Exists(defaults)) {
            MiniToml.Result d = MiniToml.parse(System.IO.File.ReadAllText(defaults));
            foreach ((string k, string v) in d.Values) values[k] = v;
            problems.AddRange(d.Problems.Select(p => $"{Defaults}: {p}"));
        }
        try {
            if (!System.IO.File.Exists(path) && System.IO.File.Exists(defaults)) {
                Directory.CreateDirectory(ctx.DataFolder);
                System.IO.File.Copy(defaults, path);
            }
            if (System.IO.File.Exists(path)) {
                MiniToml.Result r = MiniToml.parse(System.IO.File.ReadAllText(path));
                foreach ((string k, string v) in r.Values) values[k] = v;
                problems.AddRange(r.Problems.Select(p => $"{File}: {p}"));
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) {
            problems.Add($"{path}: {e.Message}; the defaults stand");
        }
        return new ModSettings(path, values, problems);
    }

    /// <summary>
    ///     Writes values into <c>settings.toml</c>: each key's value replaced on its line (its comment and every other
    ///     line kept), a key the file lacks added to its table. <paramref name="values" /> are TOML literals
    ///     (<c>"\"monitor\""</c>, <c>"true"</c>, <c>"120.0"</c>). This object keeps the values it read.
    /// </summary>
    /// <exception cref="IOException">The file cannot be read or written.</exception>
    public void Write(IEnumerable<KeyValuePair<string, string>> values) {
        string text = System.IO.File.Exists(Path) ? System.IO.File.ReadAllText(Path) : "";
        string next = text;
        foreach ((string key, string literal) in values) next = MiniToml.set(next, key, literal);
        if (next == text) return;
        Directory.CreateDirectory(System.IO.Path.GetDirectoryName(Path) ?? ".");
        string temp = Path + ".tmp";
        System.IO.File.WriteAllText(temp, next);
        System.IO.File.Move(temp, Path, overwrite: true);
    }
}
