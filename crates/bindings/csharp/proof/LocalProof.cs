using System.Runtime.CompilerServices;
using System.Text;
using System.Text.Json;
using TerminalEngine;

/// <summary>Exercise real local PTYs through the installed package.</summary>
internal static class LocalProof
{
    internal static void Run(string fixture)
    {
        SharedVectors(fixture);
        ListenerOwnership();
        ListenerFailures();
        WaitsAndGuards();
        ConfiguredLaunch();
        Documents();
        Controllers();
        Observers();
        Console.WriteLine("C# installed local PTY, callbacks, errors, documents and controllers: passed");
    }

    private static Session Spawn(string script, IEventListener? listener = null) =>
        Session.Spawn("/bin/sh", ["-c", script], 80, 24, listener);

    private static Observation Wait(Session session, string text)
    {
        using var operation = session.WaitText(text, Check.TimeoutMs);
        return operation.Result();
    }

    private static InteractionEffect.Ignored Ignored(InteractionResult result) =>
        result.Effect as InteractionEffect.Ignored
        ?? throw new InvalidOperationException($"Expected an ignored interaction: {result.Effect}");

    // The operation can apply or report a typed engine error. A wire error is a failure.
    private static void Dispatches(Func<InteractionResult> operation)
    {
        try
        {
            operation().Dispose();
        }
        catch (BindingException)
        {
            // The typed error was decoded.
        }
    }

    private static void SharedVectors(string fixture)
    {
        var settings = new Dictionary<string, string>();
        var vectors = new List<(string Id, string Text, int Code)>();
        foreach (var fields in File.ReadLines(fixture).Select(static line => line.Split('\t')))
        {
            if (fields is ["vector", var id, var text, var code])
            {
                vectors.Add((id, text, int.Parse(code)));
            }
            else
            {
                settings.Add(fields[0], fields[1]);
            }
        }

        Check.That(settings["schema"] == "1" && vectors.Count > 0);
        var results = vectors.Select(vector => SharedVector(settings, vector.Id, vector.Text, vector.Code)).ToArray();
        Console.WriteLine("CONFORMANCE_JSON=" + JsonSerializer.Serialize(results));
    }

    private static object SharedVector(Dictionary<string, string> settings, string id, string text, int code)
    {
        var errors = new List<string>();
        Check.Throws<BindingException.InvalidCondition>(() => Condition.FromJson("{"));
        errors.Add("invalid_condition");
        uint columns = uint.Parse(settings["columns"]), rows = uint.Parse(settings["rows"]);
        uint resizedColumns = uint.Parse(settings["resizedColumns"]), resizedRows = uint.Parse(settings["resizedRows"]);
        using var session = Session.SpawnWithOptions(new SpawnOptions
        {
            Program = "/bin/sh",
            Arguments = ["-c", settings["script"]],
            Columns = columns,
            Rows = rows,
            WorkingDirectory = "/tmp",
            Environment = new Dictionary<string, string>
            {
                ["BINDING_TITLE"] = settings["title"],
                ["BINDING_LITERAL"] = settings["literal"],
                ["BINDING_EXIT_CODE"] = code.ToString(),
            },
            InheritEnvironment = false,
        });
        var ready = Wait(session, "ready");
        Check.That(ready.Alive && ready.Columns == columns && ready.Rows == rows);
        Check.That(ready.Text.Contains("value:" + settings["literal"]));
        Check.That(ready.Intelligence.Title?.Text == settings["title"]);
        Check.That(ready.Intelligence.Shell?.Phase == ShellPhase.PromptStart);
        Check.Throws<BindingException.StaleRevision>(() => session.Send(
            "must-not-arrive"u8, new RevisionGuard { Frame = 0, Output = null, Signal = null }));
        errors.Add("stale_revision");

        using (var controller = session.InteractiveController())
        {
            Ignored(controller.CommitText("must-not-arrive"));
            controller.SetInputOwned(true);
            controller.Focus(true).Dispose();
            using var typed = controller.Key(Check.Key(PhysicalKey.Unidentified, settings["typedPrefix"]));
            Check.That(typed.Effect is InteractionEffect.InputSent);
        }

        session.Resize(resizedColumns, resizedRows);
        session.Focus(false);
        session.Focus(true);
        session.Paste(Encoding.UTF8.GetBytes(settings["paste"]));
        var input = Encoding.UTF8.GetBytes(text);
        using var receipt = session.Send(input);
        using var enter = session.Key(Check.Enter);
        var prefix = (ulong)Encoding.UTF8.GetByteCount(settings["typedPrefix"] + settings["paste"]);
        Check.That(receipt.SessionId() == ready.SessionId && enter.SessionId() == ready.SessionId);
        Check.That(receipt.Start() == prefix && receipt.End() - receipt.Start() == (ulong)input.Length);
        Check.That(enter.Start() == receipt.End() && enter.End() - enter.Start() == 1);

        using var exit = session.WaitExit(Check.TimeoutMs);
        var final = exit.Result();
        var received = settings["typedPrefix"] + settings["paste"] + text;
        Check.That(final.Text.Contains("received:" + received));
        Check.That(!final.Alive && final.OutputDrained && final.ExitCode == code);
        Check.That(final.Columns == resizedColumns && final.Rows == resizedRows);
        var delivery = session.InputDelivery(receipt);
        Check.That(delivery.State == InputDeliveryState.Delivered);
        Check.That(delivery.AcceptedBytes == (ulong)input.Length && delivery.DeliveredBytes == (ulong)input.Length);
        Check.That(session.Observe().Text == final.Text);
        session.Shutdown();
        Check.Throws<BindingException.Closed>(() => session.Observe());
        errors.Add("closed");
        return new
        {
            id,
            received,
            exitCode = final.ExitCode,
            columns = final.Columns,
            rows = final.Rows,
            receiptStart = receipt.Start(),
            receiptBytes = receipt.End() - receipt.Start(),
            keyBytes = enter.End() - enter.Start(),
            deliveredBytes = delivery.DeliveredBytes,
            errors,
        };
    }

    private sealed class Recorder : IEventListener
    {
        internal readonly List<(ulong Sequence, Event Value)> Events = [];
        internal readonly HashSet<int> Threads = [];
        internal volatile Session? Target;
        internal volatile bool RejectedReentry;

        public void OnEvent(ulong sequence, Event @event)
        {
            Events.Add((sequence, @event));
            Threads.Add(Environment.CurrentManagedThreadId);
            if (!RejectedReentry && Target is { } session)
            {
                try
                {
                    session.Observe();
                }
                catch (BindingException.ReentrantCall)
                {
                    RejectedReentry = true;
                }
            }
        }
    }

    private sealed class Faulty : IEventListener
    {
        public void OnEvent(ulong sequence, Event @event) =>
            throw new InvalidOperationException("expected-listener-failure");
    }

    private static void ListenerOwnership()
    {
        Released(RecordSession());
        Released(RejectSpawn());

        static void Released(WeakReference listener)
        {
            GC.Collect();
            GC.WaitForPendingFinalizers();
            GC.Collect();
            Check.That(!listener.IsAlive, "the final native callback releases the listener");
        }
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    private static WeakReference RecordSession()
    {
        var listener = new Recorder();
        using var session = Spawn("printf 'ready\\n'; read -r line; printf 'got:%s\\n' \"$line\"; exit 7", listener);
        listener.Target = session;
        // Collections must not move or release the listener while the native owner uses it.
        GC.Collect();
        Wait(session, "ready");
        session.Resize(101, 37);
        using var receipt = session.Send("events\r"u8);
        using var exit = session.WaitExit(Check.TimeoutMs);
        Check.That(exit.Result() is { ExitCode: 7, OutputDrained: true });
        // Shutdown joins the owner thread, so the recorded events are complete.
        session.Shutdown();
        Check.That(listener.RejectedReentry);
        Check.That(listener.Threads.Count == 1 && !listener.Threads.Contains(Environment.CurrentManagedThreadId));
        var sequences = listener.Events.Select(static item => item.Sequence).ToArray();
        Check.That(sequences.Zip(sequences.Skip(1)).All(static pair => pair.First < pair.Second));
        var events = listener.Events.Select(static item => item.Value).ToArray();
        var output = events.OfType<Event.Output>().SelectMany(static item => item.Bytes).ToArray();
        Check.That(Encoding.UTF8.GetString(output).Contains("got:events"));
        Check.That(events.OfType<Event.Resize>().Any(static item => item is { Columns: 101, Rows: 37 }));
        Check.That(events.OfType<Event.Exit>().Single().Code == 7);
        Check.That(events.OfType<Event.Drained>().Any());
        return new WeakReference(listener);
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    private static WeakReference RejectSpawn()
    {
        var listener = new Recorder();
        var error = Check.Throws<BindingException.Engine>(
            () => Session.Spawn("/definitely/missing/terminal-engine-command", [], 80, 24, listener));
        Check.That(error.Category == EngineErrorCategory.Io && error.Detail.Length > 0);
        Check.That(listener.Events.Count == 0);
        return new WeakReference(listener);
    }

    private static void ListenerFailures()
    {
        var original = Console.Error;
        using var captured = new StringWriter();
        Console.SetError(captured);
        try
        {
            using var session = Spawn("printf 'ready\\n'; read -r quit", new Faulty());
            Wait(session, "ready");
            session.Shutdown();
            // SetError adds a synchronized wrapper. Shutdown already joined the callback thread.
            Check.That(captured.ToString().Contains("expected-listener-failure"));
        }
        finally
        {
            Console.SetError(original);
        }
    }

    private static void WaitsAndGuards()
    {
        using var session = Spawn("stty -echo; printf 'ready\\n'; read -r line; printf 'got:%s\\n' \"$line\"; read -r quit");
        var ready = Wait(session, "ready");
        using var condition = Condition.FromJson("""{"visible_text":"got:hello"}""");
        using (var json = JsonDocument.Parse(condition.ToJson()))
        {
            Check.That(json.RootElement.GetProperty("visible_text").GetString() == "got:hello");
        }

        var stale = new RevisionGuard { Frame = null, Output = null, Signal = ready.SignalRevision ^ (1UL << 63) };
        var error = Check.Throws<BindingException.StaleRevision>(() => session.Send("must-not-arrive\r"u8, stale));
        Check.That(error.Expected == stale && error.Actual.Signal != stale.Signal);
        Check.Throws<BindingException.StaleRevision>(() => session.Paste("must-not-arrive"u8, stale));
        using (var rejected = session.Interact("must-not-arrive\r"u8, condition, Check.TimeoutMs, stale))
        {
            Check.Throws<BindingException.StaleRevision>(() => rejected.Result());
            Check.That(rejected.InputReceipts().Count == 0);
        }

        using (var missing = session.WaitText("never-emitted-marker", Check.TimeoutMs))
        {
            Check.Throws<BindingException.Busy>(() => session.WaitText("second-marker", Check.TimeoutMs));
            var waiter = Task.Run(() => Check.Throws<BindingException.Cancelled>(() => missing.Result()));
            missing.Cancel();
            Check.That(waiter.Wait((int)Check.TimeoutMs), "cancel wakes the blocked wait");
        }

        using (var timeout = session.WaitText("never-emitted-marker", 10))
        {
            Check.Throws<BindingException.TimedOut>(() => timeout.Result());
        }

        using (var interaction = session.Interact("hello\r"u8, condition, Check.TimeoutMs))
        {
            Check.That(interaction.Result().Text.Contains("got:hello"));
            Check.Throws<BindingException.AlreadyCompleted>(() => interaction.Result());
            var receipts = interaction.InputReceipts();
            Check.That(receipts.Aggregate(0UL, static (sum, item) => sum + item.End() - item.Start()) == 6);
            foreach (var receipt in receipts)
            {
                Check.That(session.InputDelivery(receipt).State == InputDeliveryState.Delivered);
                receipt.Dispose();
                Check.Throws<ObjectDisposedException>(() => receipt.Start());
            }
        }

        using (var satisfied = session.Wait(condition, Check.TimeoutMs))
        {
            Check.That(satisfied.Result().Text.Contains("got:hello"));
        }

        Check.Throws<EncoderFallbackException>(() => session.WaitText("\uD800", 10));
        Check.That(session.BenchmarkRevision(4) is { Iterations: 4, Revision: > 0 } && session.Revision() > 0);
        var pending = session.WaitText("never-emitted-marker", Check.TimeoutMs);
        session.Shutdown();
        Check.Throws<BindingException.Closed>(() => pending.Result());
        pending.Dispose();
        pending.Dispose();
        session.Dispose();
        Check.Throws<ObjectDisposedException>(() => session.Observe());
    }

    private static void ConfiguredLaunch()
    {
        const string script =
            "stty -echo; printf 'literal:%s parent:%s\\nready\\n' \"$BINDING_LITERAL\" \"${BINDING_PARENT_ONLY-unset}\"; " +
            "read -r line; printf 'reply:%s\\n' \"$line\"; read -r quit";
        Check.That(Environment.GetEnvironmentVariable("BINDING_PARENT_ONLY") is not null, "check.sh sets BINDING_PARENT_ONLY");
        using var session = Session.SpawnWithOptions(new SpawnOptions
        {
            Program = "/bin/sh",
            Arguments = ["-c", script],
            Columns = 100,
            Rows = 24,
            WorkingDirectory = null,
            Environment = new Dictionary<string, string> { ["BINDING_LITERAL"] = "$literal é" },
            InheritEnvironment = false,
            Terminal = new TerminalSettings
            {
                SemanticCapture = SemanticCapture.Metadata,
                ReplyPolicy = ReplyPolicy.HostManaged,
                TitleReportEnabled = false,
                ClipboardWriteMaxBytes = 17,
                ImageStorageLimit = 1024,
            },
            Retention = new RetentionSettings { CommandCapacity = 64, TimelineCapacity = 5000 },
            Owner = new OwnerSettings { MailboxCapacity = 32, RequestsPerTurn = 8 },
            PendingOperationLimit = 2,
        });
        Check.That(Wait(session, "ready").Text.Contains("literal:$literal é parent:unset"));
        var effective = session.EffectiveConfiguration();
        Check.That(effective.Terminal is
        {
            SemanticCapture: SemanticCapture.Metadata, ReplyPolicy: ReplyPolicy.HostManaged,
            TitleReportEnabled: false, ClipboardWrite: false, ClipboardWriteMaxBytes: 17, ImageStorageLimit: 1024,
        });
        Check.That(effective.Retention is { CommandCapacity: 64, PromptCapacity: 256, TimelineCapacity: 5000 });
        Check.That(effective.Owner is { MailboxCapacity: 32, RequestsPerTurn: 8 });
        Check.That(effective.PendingOperationLimit == 2);
        session.SubmitHostReply("host-reply\r"u8);
        Wait(session, "reply:host-reply");
        session.Shutdown();
    }

    private static void Documents()
    {
        using var session = Spawn(
            "stty -echo; printf 'ready\\n'; read -r first; " +
            "printf '\\033]133;C\\007public-é\\n\\033]133;D;0\\007stage-two\\n'; read -r second; " +
            "printf '\\033]133;C\\007private-secret\\n\\033]133;D;1\\007done\\n'; read -r quit");
        Wait(session, "ready");
        Check.That(session.DocumentJson() is null);
        Check.That(session.SetSemanticTimelineCapacity(8) == 8);
        session.StartDocument(new DocumentOptions
        {
            MaxCommands = 8, MaxBytes = 8192, MaxOutputBytes = 4096, CaptureScreens = false,
        });
        session.Send("first\r"u8).Dispose();
        Wait(session, "stage-two");
        var hit = session.SearchDocument("é", 8).Single();
        var output = session.ResolveDocument(hit.Reference)!;
        Check.That(Encoding.UTF8.GetBytes(output)[(int)hit.Start..(int)hit.End].AsSpan().SequenceEqual("é"u8));
        var query = new DocumentQuery
        {
            Literal = null,
            Exit = new DocumentExitFilter.Code(0),
            Boundary = null,
            Availability = DocumentAvailability.Any,
            After = null,
            Before = null,
            Order = DocumentOrder.OldestFirst,
        };
        var page = session.DocumentPage(query, null, 1)!;
        var command = page.Commands.Single();
        Check.That(command.Reference == hit.Reference && command.ExitCode == 0);
        Check.That(command.Output is DocumentOutput.Available available && available.Text == output);
        var safe = Encoding.UTF8.GetString(session.ExportDocument(query, false, false, 8192)!);
        using (var export = JsonDocument.Parse(safe))
        {
            var first = export.RootElement.GetProperty("commands")[0];
            Check.That(first.GetProperty("output").GetProperty("value").GetString() == "privacy");
        }

        Check.Throws<BindingException>(() => session.ExportDocument(query, true, false, 1));
        session.SetDocumentCapture(false);
        session.Send("second\r"u8).Dispose();
        Wait(session, "done");
        Check.That(!session.DocumentJson()!.Contains("private-secret"));
        var history = session.CommandHistory();
        Check.That(history.Any(static item => item is { Failed: true, ExitCode: 1 }));
        _ = session.ScrollToCommand(history[0].Id);
        using (var timeline = JsonDocument.Parse(session.SemanticTimelineJson(0)))
        {
            Check.That(timeline.RootElement.GetProperty("enabled").GetBoolean());
            Check.That(timeline.RootElement.GetProperty("entries").GetArrayLength() > 0);
        }

        Check.That(!session.DiagnosticsJson().Contains("private-secret"));
        session.StopDocument();
        Check.That(session.ResolveDocument(hit.Reference) == output);
        session.ClearDocument();
        Check.That(session.DocumentJson() is null && session.DocumentPage(query, null, 1) is null);
        session.Shutdown();
    }

    private static void Controllers()
    {
        using var session = Spawn(
            "printf 'ready\\n'; read -r first; printf 'first:%s\\n' \"$first\"; " +
            "read -r second; printf 'second:%s\\n' \"$second\"; read -r quit");
        Wait(session, "ready");
        using var controller = session.InteractiveController();
        Check.That(Ignored(controller.CommitText("must-not-arrive")).Reason == IgnoreReason.ReadOnly);
        controller.SetInputOwned(true);
        Check.That(Ignored(controller.CommitText("unfocused")).Reason == IgnoreReason.Unfocused);
        controller.Focus(true).Dispose();
        controller.Preedit("preedit-secret").Dispose();
        controller.CommitText("é").Dispose();
        controller.Key(Check.Enter).Dispose();
        Check.That(!Wait(session, "first:é").Text.Contains("preedit-secret"));
        Check.Throws<BindingException.Engine>(
            () => controller.Key(Check.Key(PhysicalKey.Unidentified, "must-not-arrive", 0xD800)));

        using (var rejected = ReviewPaste(controller, "rejected\n"u8))
        {
            controller.DecidePaste(rejected.Token, false).Dispose();
            Check.That(Ignored(controller.DecidePaste(rejected.Token, true)).Reason == IgnoreReason.StalePaste);
        }

        using (var approved = ReviewPaste(controller, "approved\n"u8))
        {
            controller.DecidePaste(approved.Token, true).Dispose();
        }

        Check.That(!Wait(session, "second:approved").Text.Contains("second:rejected"));
        Dispatches(controller.Deadline);
        Dispatches(controller.Cancel);
        Dispatches(() => controller.ActivateLink(0, 0));
        Dispatches(() => controller.Scroll(new ScrollEvent
        {
            Delta = -1, Column = 0, Row = 0, Modifiers = 0, ForceLocal = true,
        }));
        Dispatches(() => controller.ScrollAxes(new ScrollAxesEvent
        {
            Horizontal = 0.5, Vertical = -1.5, Column = 0, Row = 0, Modifiers = 0, ForceLocal = true,
        }));
        session.Shutdown();
    }

    // The effect owns its token. The caller disposes the returned effect.
    private static InteractionEffect.ReviewPaste ReviewPaste(InteractiveController controller, ReadOnlySpan<byte> bytes)
    {
        using var request = controller.RequestPaste();
        var token = ((InteractionEffect.ReadClipboard)request.Effect).Token;
        var review = (InteractionEffect.ReviewPaste)controller.ProvidePaste(token, bytes).Effect;
        Check.That(review.ContainsLineBreaks && review.ByteLen == (ulong)bytes.Length);
        return review;
    }

    private static void Observers()
    {
        using var session = Spawn("printf 'alpha beta\\nready\\n'; read -r quit");
        Wait(session, "ready");
        Check.That(session.Read("viewport", "plain").Contains("alpha beta"));
        using var observer = session.ObserverView();
        using var controller = observer.Controller();
        Check.Throws<BindingException.Engine>(() => controller.SetInputOwned(true));
        Check.That(Ignored(controller.Key(Check.Enter)).Reason == IgnoreReason.ReadOnly);
        Check.That(observer.Read("viewport", "plain").Contains("ready"));
        _ = observer.Revision();

        var search = (InteractionEffect.SearchChanged)controller.Search("beta").Effect;
        using (var result = JsonDocument.Parse(search.Json))
        {
            Check.That(result.RootElement.GetProperty("total_matches").GetInt32() == 1);
        }

        Dispatches(() => controller.SearchNext(previous: true));
        foreach (var action in new[] { PointerAction.Press, PointerAction.Release })
        {
            controller.Pointer(new PointerInput
            {
                Action = action,
                Button = PointerButton.Left,
                Column = 0,
                Row = 0,
                ColumnFraction = 0.1,
                RowFraction = 0.5,
                Modifiers = 0,
                ClickCount = 2,
                ForceSelection = true,
            }).Dispose();
        }

        Check.That(controller.Copy().Effect is InteractionEffect.WriteClipboard { Text: "alpha" });
        controller.ClearSelection().Dispose();
        Check.That(Ignored(controller.Copy()).Reason == IgnoreReason.NoSelection);
        session.Shutdown();
        Check.Throws<BindingException.Closed>(() => observer.Read("viewport", "plain"));
    }
}
