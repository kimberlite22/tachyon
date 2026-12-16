using System;
using System.IO;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace TachyonDesk;

// Offline checks exercise the real protocol and ownership logic without opening a session.
static class Checks
{
    static void Require(bool ok)
    {
        if (!ok) throw new InvalidDataException("Desktop check failed.");
    }

    static void Refuses(Action run)
    {
        try { run(); }
        catch (InvalidOperationException) { return; }
        catch (ArgumentException) { return; }
        throw new InvalidDataException("Unsafe action allowed.");
    }

    internal static int Run()
    {
        var t=new Turn();
        Require(t.Claim("a","One"));
        int revision=t.Revision;
        t.Check("a",revision);
        Refuses(()=>t.Claim("b","Two"));
        t.Switch("human");
        Refuses(()=>t.Check("a",revision));
        t.Switch("agent");
        Refuses(()=>t.Check("a",revision));
        t.Check("a",t.Revision);
        t.Switch("stopped");
        Refuses(()=>t.Claim("a","One"));
        t.Switch("agent");
        Require(t.Claim("b","Two"));
        t.Release("a");
        t.Check("b",t.Revision);
        t.Release("b");
        Require(t.Owner==null);
        Require(Input.Code("Ctrl")==17 && Input.Code("Enter")==13);
        Require(Input.ViewerKey("Ctrl+\uf702")=="Ctrl+Left");
        Require(Input.ViewerKey("Shift+\x10")=="");
        Require(Input.ViewerKey("\n")=="Enter");
        Require(Input.ViewerKey("Shift+A")=="A");
        Refuses(()=>Input.Code("0x10"));
        Refuses(()=>Input.Validate(1280,0));
        Refuses(()=>Input.Validate(0,-1));
        foreach (var tool in Mcp.Tools.Keys) {
            var schema=JsonSerializer.SerializeToNode(Mcp.Schema(tool))!;
            Require(schema["name"]!.ToString()=="desk_"+tool);
        }
        var request=JsonNode.Parse("""{"method":"tools/call","params":{"name":"desk_capture","arguments":{"viewer":"take"}}}""")!.AsObject();
        object Mock(object op) {
            var json=JsonSerializer.SerializeToNode(op)!;
            Require(json["viewer"]==null && json["client"]!.ToString()=="owner");
            return new {png="YWJj"};
        }
        var result=Mcp.Invoke(request,"owner",op=>JsonSerializer.SerializeToNode(Mock(op))!.AsObject());
        Require(JsonSerializer.SerializeToNode(result)!["content"]![0]!["type"]!.ToString()=="image");
        Console.WriteLine("Desktop protocol, takeover, ownership and input checks passed.");
        return 0;
    }
}
