using System;
using System.IO;
using System.Linq;
using System.Text.Json.Nodes;

namespace TachyonDesk;

sealed partial class Desktop
{
    internal static void ValidateApp(string app)
    {
        if (!IsSystemCalculator(app) && (!app.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) ||
            app.StartsWith(@"\\") || (!Path.IsPathFullyQualified(app) && Path.GetFileName(app) != app)))
            throw new ArgumentException("Use an executable name or local absolute path.");
    }

    internal static void ValidateAction(JsonObject step, string? action = null)
    {
        string Text(string key) => step[key]?.GetValue<string>() ?? throw new ArgumentException("Missing " + key);
        int Number(string key) => step[key]?.GetValue<int>() ?? throw new ArgumentException("Missing " + key);
        string tool = action ?? Text("tool");
        if (!Mcp.BatchTools.Contains(tool))
            throw new ArgumentException($"Unsupported batch action. Use {string.Join(", ", Mcp.BatchTools)}.");
        foreach (var field in Mcp.Tools[tool].fields.Split(' '))
        {
            string key = field.TrimEnd('?');
            if (field.EndsWith('?') && !step.ContainsKey(key)) continue;
            if (key is "ms" or "x" or "y" or "endX" or "endY" or "delta") _ = Number(key);
            else _ = Text(key);
        }
        if (step.ContainsKey("ms")) _ = Number("ms");
        if (step["element"] != null && (tool is not ("click" or "fill") || Text("element").Length == 0))
            throw new ArgumentException("Invalid element action.");
        if (tool is "scroll" or "drag" || (tool == "click" && step["element"] == null))
            Input.Validate(Number("x"), Number("y"));
        int ms = step["ms"]?.GetValue<int>() ?? 1;
        switch (tool)
        {
            case "open":
                ValidateApp(Text("app"));
                if (ms is < 1 or > 15000) throw new ArgumentException("Wait 1 to 15000 ms for the app's window.");
                break;
            case "wait":
                if (Text("text").Length == 0 || ms is < 1 or > 10000)
                    throw new ArgumentException("Supply text and a timeout of 1 to 10000 ms.");
                break;
            case "click":
                if (step["button"] != null && Text("button") is not ("left" or "right" or "middle"))
                    throw new ArgumentException("Unknown button.");
                break;
            case "drag": Input.Validate(Number("endX"), Number("endY")); break;
            case "scroll" when Number("delta") is < -100 or > 100:
                throw new ArgumentException("Wheel delta out of range.");
            case "type" when Text("text").Length > 4096:
                throw new ArgumentException("Type up to 4096 characters at a time.");
            case "press": Input.ChordCodes(Text("key"), ms); break;
        }
    }

    sealed class TargetLost : Exception { }

    internal static object Deliver(string tool, Func<Action, object> dispatch)
    {
        bool attempted = false;
        try { return dispatch(() => attempted = true); }
        catch (Exception) when (attempted)
        {
            return new JsonObject
            {
                ["inputError"] = "Input may have been delivered. Completion could not be confirmed.",
                ["tool"] = tool, ["attempted"] = true, ["delivery"] = "unknown", ["retryInput"] = false
            };
        }
    }

    // No provider exception text or field contents cross the pipe. A throwing
    // provider may already have processed the assignment.
    internal static JsonObject WriteEdit(Action write, Func<bool> verify)
    {
        var result = new JsonObject { ["attempted"] = true, ["retryInput"] = false, ["verified"] = false };
        try { write(); }
        catch (Exception)
        {
            result["write"] = "unknown";
            result["verification"] = "unavailable";
            result["editError"] = "The provider did not confirm delivery.";
            return result;
        }
        result["write"] = "sent";
        try
        {
            bool match = verify();
            result["verified"] = match;
            result["verification"] = match ? "matched" : "mismatch";
            if (!match) result["editError"] = "The resulting value differed.";
        }
        catch (TargetLost)
        {
            result["verification"] = "unavailable";
            result["editError"] = "The write was sent but the target or session could no longer be verified.";
        }
        catch (Exception)
        {
            result["verification"] = "unavailable";
            result["editError"] = "The resulting value could not be read.";
        }
        return result;
    }
}
