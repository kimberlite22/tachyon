using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Automation;

namespace TachyonDesk;

// A provider may block inside a native call. Only publish completed rows. A late
// return cannot change a view, IDs or a diff baseline after it has been handed out.
sealed class ControlScan
{
    internal const int Limit = 240;
    internal const int Budget = 5000;
    internal int BudgetMs;
    internal int Visited, ProviderErrors;
    internal bool Limited, TimedOut, Busy;
    internal bool Partial => Limited || TimedOut || Busy || ProviderErrors != 0;
    internal object Coverage => new
    {
        budgetMs = BudgetMs, visited = Visited, limit = Limit, traversalLimited = Limited, providerErrors = ProviderErrors,
        timedOut = TimedOut, busy = Busy, partial = Partial
    };

    internal static string? Clip(JsonObject row, string field, string? text)
    {
        if (text == null || text.Length <= Limit) return text;
        row[field + "Truncated"] = true;
        row[field + "Length"] = text.Length;
        return text[..(char.IsHighSurrogate(text[Limit - 1]) ? Limit - 1 : Limit)];
    }

    // One stalled app leaves room for a different foreground window without
    // accumulating an unbounded pool of native calls on repeated reads.
    static readonly SemaphoreSlim slots = new(2);
    volatile bool stopped;
    readonly object gate = new();

    internal void Run(Action<ControlScan> walk, int ms = Budget)
    {
        BudgetMs = ms;
        if (!slots.Wait(0)) { Busy = true; return; }
        var task = Task.Run(() =>
        {
            try { RunWorker(walk); }
            finally { slots.Release(); }
        });
        try
        {
            if (!task.Wait(ms)) lock (gate) { stopped = true; TimedOut = true; }
        }
        catch (AggregateException) { task.GetAwaiter().GetResult(); }
    }

    internal void RunWorker(Action<ControlScan> walk)
    {
        // Both UIA bounds and notice hit testing use physical pixels.
        // ThreadPool workers do not inherit the caller's DPI context.
        var old = PcWindow.SetDpi(new IntPtr(-4));
        try { if (!stopped) walk(this); }
        finally { PcWindow.SetDpi(old); }
    }

    internal void Publish(Action add)
    {
        lock (gate) if (!stopped) add();
    }

    static bool ProviderFailure(Exception e) => e is ElementNotAvailableException or
        COMException or InvalidOperationException or ArgumentException or TimeoutException or
        UnauthorizedAccessException or NotSupportedException;

    internal void Read(IntPtr window, Action check, Func<AutomationElement, Action?> inspect, int ms = Budget, Func<bool>? done = null)
    {
        Run(scan =>
        {
            var walker = TreeWalker.ControlViewWalker;
            scan.Walk(() => AutomationElement.FromHandle(window), check, c =>
                {
                    var add = inspect(c);
                    if (done == null || add == null) return add;
                    return () => { add(); if (done()) stopped = true; };
                },
                c => c.Current.IsPassword, c => walker.GetFirstChild(c), c => walker.GetNextSibling(c));
        }, ms);
    }

    internal void Walk<T>(Func<T> root, Action check, Func<T, Action?> inspect,
        Func<T, bool> password, Func<T, T?> first, Func<T, T?> sibling) where T : class
    {
        var pending = new Queue<T>();
        check();
        try { pending.Enqueue(root()); }
        catch (Exception e) when (ProviderFailure(e)) { Publish(() => ProviderErrors++); return; }
        int count = 0;
        while (!stopped && pending.TryDequeue(out var c))
        {
            check(); // Permission or focus failures must escape the provider error handler.
            count++;
            Publish(() => Visited++);
            try
            {
                if (password(c) || stopped) continue;
                var add = inspect(c);
                if (add != null) Publish(add);
            }
            catch (Exception e) when (ProviderFailure(e)) { Publish(() => ProviderErrors++); continue; }
            if (stopped || Limited) continue;
            try
            {
                for (var child = first(c); child != null && !stopped; child = sibling(child))
                {
                    if (pending.Count + count >= Limit) { Publish(() => Limited = true); break; }
                    pending.Enqueue(child);
                }
            }
            catch (Exception e) when (ProviderFailure(e)) { Publish(() => ProviderErrors++); }
        }
    }
}
