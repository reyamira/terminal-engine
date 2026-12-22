using System.Reflection;
using System.Text.Json;
using TerminalEngine;

/// <summary>Compare the installed assembly's public API with every declaration in the installed schema.</summary>
internal static class SchemaParity
{
    private const BindingFlags Declared =
        BindingFlags.Public | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly;

    // Public types that belong to the client runtime, not to the schema.
    private static readonly Type[] RuntimeTypes =
        [typeof(Sdk), typeof(SdkObject), typeof(SdkException), typeof(TerminalEngineException), typeof(IEventListener)];

    private static readonly Assembly Client = typeof(Sdk).Assembly;
    private static readonly NullabilityInfoContext Nullability = new();

    internal static void Run(string path)
    {
        using var document = JsonDocument.Parse(File.ReadAllBytes(path));
        var schema = document.RootElement;
        var features = schema.GetProperty("features").EnumerateArray().Select(static item => item.GetString());
        Check.That(features.SequenceEqual(["local", "remote", "device", "directory"]));

        var types = schema.GetProperty("types").EnumerateObject().ToArray();
        foreach (var type in types)
        {
            CheckType(type.Name, type.Value);
        }

        var expected = types.Select(static type => PublicType(type.Name, type.Value)).Concat(RuntimeTypes).ToHashSet();
        var actual = Client.GetExportedTypes().Where(static type => !type.IsNested).ToHashSet();
        Check.That(actual.SetEquals(expected), "public types match the schema");

        var methods = schema.GetProperty("methods").EnumerateArray().ToArray();
        foreach (var method in methods)
        {
            CheckMethod(method);
        }

        // Each owner exposes its schema methods and no others.
        foreach (var group in methods.GroupBy(static method => Owner(method)))
        {
            var declared = group.Key.GetMethods(Declared).Select(static method => method.Name).Order();
            Check.That(declared.SequenceEqual(group.Select(static method => Pascal(Text(method, "name"))).Order()),
                $"{group.Key} methods match the schema");
        }

        // The first call also makes the client compare its embedded schema with the library.
        using var build = JsonDocument.Parse(Sdk.NativeBuildInfo());
        Check.That(build.RootElement.GetProperty("features").GetArrayLength() >= 4, "native build has all features");
        CheckLoadedLibrary();
        Console.WriteLine($"C# API parity: {methods.Length} methods and {types.Length} types passed");
    }

    private static void CheckType(string name, JsonElement spec)
    {
        var type = PublicType(name, spec);
        switch (Text(spec, "kind"))
        {
            case "object":
                Check.That(type.IsSealed && type.IsSubclassOf(typeof(SdkObject)), $"{name} is an SDK object");
                break;
            case "record":
                Check.That(type.IsSealed, $"{name} is a record");
                CheckProperties(type, spec, tuple: false);
                CheckDefaults(type, spec);
                break;
            case "error":
                Check.That(type.IsAbstract && type.IsSubclassOf(typeof(TerminalEngineException)), $"{name} is an exception");
                CheckVariants(type, spec);
                break;
            case "enum" when type.IsEnum:
                var variants = spec.GetProperty("variants").EnumerateArray().ToArray();
                Check.That(!variants.Any(HasFields), $"{name} has no variant fields");
                Check.That(Enum.GetNames(type).Length == variants.Length, $"{name} variant count");
                for (var tag = 0; tag < variants.Length; tag++)
                {
                    Check.That(Enum.GetName(type, tag) == Text(variants[tag], "name"), $"{name} variant {tag}");
                }

                break;
            case "enum":
                Check.That(type.IsAbstract, $"{name} is a closed union");
                CheckVariants(type, spec);
                break;
            case var kind:
                throw new InvalidOperationException($"Unknown schema kind for {name}: {kind}");
        }
    }

    private static void CheckVariants(Type type, JsonElement spec)
    {
        var variants = spec.GetProperty("variants").EnumerateArray().ToArray();
        var nested = type.GetNestedTypes().Select(static item => item.Name).ToHashSet();
        Check.That(nested.SetEquals(variants.Select(static item => Text(item, "name"))), $"{type} variants");
        foreach (var variant in variants)
        {
            var member = type.GetNestedType(Text(variant, "name"))!;
            Check.That(member.IsSealed && member.BaseType == type, $"{member} extends {type}");
            CheckProperties(member, variant, IsTuple(variant));
        }
    }

    private static void CheckProperties(Type type, JsonElement spec, bool tuple)
    {
        var fields = spec.GetProperty("fields").EnumerateArray().ToArray();
        var properties = type.GetProperties(Declared);
        Check.That(properties.Length == fields.Length, $"{type} property count");
        foreach (var field in fields)
        {
            var name = Pascal(Text(field, "name"));
            name = tuple || name == type.Name ? "Value" : name;
            var property = type.GetProperty(name, Declared);
            Check.That(property is not null, $"{type}.{name} exists");
            var wire = Text(field, "type");
            Check.That(property!.PropertyType == PublicType(wire), $"{type}.{name} is {wire}");
            CheckNullability(property.PropertyType, () => Nullability.Create(property), wire, $"{type}.{name}");
        }
    }

    private static void CheckDefaults(Type type, JsonElement spec)
    {
        // Reflection ignores 'required', so this instance shows only the initializers.
        var value = Activator.CreateInstance(type);
        foreach (var field in spec.GetProperty("fields").EnumerateArray())
        {
            var name = Pascal(Text(field, "name"));
            var property = type.GetProperty(name == type.Name ? "Value" : name, Declared)!;
            var required = property.IsDefined(typeof(System.Runtime.CompilerServices.RequiredMemberAttribute));
            Check.That(required != field.TryGetProperty("default", out var expected), $"{type}.{name} default");
            if (!required)
            {
                var actual = JsonSerializer.SerializeToElement(property.GetValue(value), property.PropertyType);
                Check.That(JsonElement.DeepEquals(actual, expected), $"{type}.{name} default value");
            }
        }
    }

    private static void CheckMethod(JsonElement spec)
    {
        var owner = Owner(spec);
        var name = Pascal(Text(spec, "name"));
        var method = owner.GetMethod(name, Declared);
        Check.That(method is not null, $"{owner}.{name} exists");
        Check.That(method!.IsStatic == spec.GetProperty("static").GetBoolean(), $"{owner}.{name} receiver");
        var arguments = spec.GetProperty("args").EnumerateArray().ToArray();
        var parameters = method.GetParameters();
        Check.That(parameters.Length == arguments.Length, $"{owner}.{name} argument count");
        foreach (var (parameter, argument) in parameters.Zip(arguments))
        {
            var wire = Text(argument, "type");
            var label = $"{owner}.{name}({parameter.Name})";
            Check.That(Pascal(parameter.Name!) == Pascal(Text(argument, "name")), $"{label} name");
            var expected = wire switch
            {
                "Option<EventListener>" => typeof(IEventListener),
                "Vec<u8>" => typeof(ReadOnlySpan<byte>),
                _ => PublicType(wire),
            };
            Check.That(parameter.ParameterType == expected, $"{label} is {wire}");
            CheckNullability(expected, () => Nullability.Create(parameter), wire, label);
        }

        var result = Text(spec, "return");
        Check.That(method.ReturnType == (result == "()" ? typeof(void) : PublicType(result)), $"{owner}.{name} result");
        CheckNullability(method.ReturnType, () => Nullability.Create(method.ReturnParameter), result, $"{owner}.{name} result");
        if (spec.GetProperty("error").GetString() is { } error)
        {
            Check.That(PublicType(error).IsSubclassOf(typeof(Exception)), $"{owner}.{name} error");
        }
    }

    private static void CheckNullability(Type type, Func<NullabilityInfo> info, string wire, string label)
    {
        if (!type.IsValueType)
        {
            var expected = wire.StartsWith("Option<", StringComparison.Ordinal)
                ? NullabilityState.Nullable : NullabilityState.NotNull;
            Check.That(info().ReadState == expected, $"{label} nullability");
        }
    }

    private static void CheckLoadedLibrary()
    {
        const string name = "libterminal_engine_interop.so";
        var loaded = File.ReadLines("/proc/self/maps")
            .Where(static line => line.Contains(name, StringComparison.Ordinal))
            .Select(static line => line[line.IndexOf('/')..]).Distinct().ToArray();
        Check.That(loaded.Length == 1 && loaded[0].StartsWith(AppContext.BaseDirectory, StringComparison.Ordinal),
            $"the installed library is loaded: {string.Join(", ", loaded)}");
    }

    // This mapping is independent of the generator, so a generator defect cannot hide itself.
    private static Type PublicType(string wire)
    {
        if (wire.StartsWith("Option<", StringComparison.Ordinal))
        {
            var inner = PublicType(wire[7..^1]);
            return inner.IsValueType ? typeof(Nullable<>).MakeGenericType(inner) : inner;
        }

        return wire switch
        {
            "bool" => typeof(bool),
            "u8" => typeof(byte),
            "i8" => typeof(sbyte),
            "u16" => typeof(ushort),
            "i16" => typeof(short),
            "u32" => typeof(uint),
            "i32" => typeof(int),
            "u64" => typeof(ulong),
            "i64" => typeof(long),
            "f32" => typeof(float),
            "f64" => typeof(double),
            "String" => typeof(string),
            "Vec<u8>" => typeof(byte[]),
            "HashMap<String,String>" => typeof(IReadOnlyDictionary<string, string>),
            _ when wire.StartsWith("Vec<", StringComparison.Ordinal) =>
                typeof(IReadOnlyList<>).MakeGenericType(PublicType(wire[4..^1])),
            _ => Named(wire),
        };
    }

    private static Type PublicType(string name, JsonElement spec) =>
        Named(Text(spec, "kind") == "error" ? ExceptionName(name) : name);

    private static Type Named(string name) =>
        Client.GetType($"TerminalEngine.{name}") ?? Client.GetType($"TerminalEngine.{ExceptionName(name)}")
        ?? throw new InvalidOperationException($"Missing public type: {name}");

    private static string ExceptionName(string name) =>
        (name.EndsWith("Error", StringComparison.Ordinal) ? name[..^5] : name) + "Exception";

    private static Type Owner(JsonElement method) =>
        method.GetProperty("owner").GetString() is { } owner ? Named(owner) : typeof(Sdk);

    private static bool HasFields(JsonElement variant) => variant.GetProperty("fields").GetArrayLength() > 0;

    private static bool IsTuple(JsonElement variant) =>
        variant.TryGetProperty("tuple", out var tuple) && tuple.GetBoolean();

    private static string Text(JsonElement value, string property) => value.GetProperty(property).GetString()!;

    private static string Pascal(string name) =>
        string.Concat(name.Split('_').Select(static word => char.ToUpperInvariant(word[0]) + word[1..]));
}
