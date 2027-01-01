using System;
using System.IO;
using System.Linq;
using System.Text.Json.Nodes;

namespace TachyonDesk;

sealed partial class Desktop
{
    static int Duration(JsonObject args, string tool) =>
        args["ms"]?.GetValue<int>() ?? tool switch { "wait" => 3000, "open" => 8000, _ => 0 };

    static string Button(JsonObject args) => args["button"]?.GetValue<string>() ?? "left";

    static bool Administrator(JsonObject args) => args.ContainsKey("administrator")
        ? args["administrator"]?.GetValue<bool>() ?? throw new ArgumentException("Expected a boolean administrator option.")
        : false;

    static void ValidateOpen(string app, int ms)
    {
        if (ms is < 1 or > 15000) throw new ArgumentException("Wait 1 to 15000 ms for the app's window.");
        if (!IsSystemCalculator(app) && (!app.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) ||
            app.StartsWith(@"\\") || (!Path.IsPathFullyQualified(app) && Path.GetFileName(app) != app)))
            throw new ArgumentException("Use an executable name or local absolute path.");
    }

    static void ValidateWait(string target, int ms)
    {
        if (target.Length == 0 || ms is < 1 or > 10000)
            throw new ArgumentException("Supply text and a timeout of 1 to 10000 ms.");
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
            if (key == "administrator") _ = Administrator(step);
            else if (Mcp.IsInteger(key)) _ = Number(key);
            else _ = Text(key);
        }
        if (step.ContainsKey("ms")) _ = Number("ms");
        if (step["element"] != null && (tool is not ("click" or "fill") || Text("element").Length == 0))
            throw new ArgumentException("Invalid element action.");
        if (tool is "scroll" or "drag" || (tool == "click" && step["element"] == null))
            Input.Validate(Number("x"), Number("y"));
        switch (tool)
        {
            case "open":
                if (Administrator(step)) AdminApp.ValidatePath(Text("app"));
                else ValidateOpen(Text("app"), Duration(step, tool));
                break;
            case "wait": ValidateWait(Text("text"), Duration(step, tool)); break;
            case "click": Input.ButtonFlag(Button(step)); break;
            case "drag": Input.Validate(Number("endX"), Number("endY")); break;
            case "scroll": Input.ValidateDelta(Number("delta")); break;
            case "type": Input.ValidateText(Text("text")); break;
            case "press": Input.ChordCodes(Text("key"), Duration(step, tool)); break;
        }
    }

    sealed class TargetLost : Exception { }

    internal static object Deliver(string tool, Func<Action, object> dispatch)
    {
        bool attempted = false;
        try { return dispatch(() => attempted = true); }
        catch (ElevationRequired) when (tool == "open")
        {
            return new JsonObject
            {
                ["inputError"] = "Windows requires administrator approval for this app.",
                ["requiresAdministrator"] = true, ["tool"] = tool, ["attempted"] = true,
                ["delivery"] = "notStarted", ["retryInput"] = false
            };
        }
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
