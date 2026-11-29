// An example mod: counts the calls of the game's main loop and its clock.
using FfxRust.Modding;

namespace Yuta.HelloHooks;

public sealed class HelloHooks : Mod {
    // symbols/ffx.sym: Sg_MainLoop (cdecl, dt), Phyre_PTimerWin32_GetTime (cdecl)
    private const uint SgMainLoop = 0x00820ae0, GetTime = 0x0042fd80;
    private static long _frames, _clock;
    private static ModContext? _ctx;

    public override void Load(ModContext ctx) {
        _ctx = ctx;
        ctx.Hook(SgMainLoop, OnMainLoop);
        ctx.Hook(GetTime, OnGetTime);
    }

    private static void OnMainLoop(ref Call call) {
        call.Next();
        if (IsMilestone(++_frames)) _ctx!.Log($"Sg_MainLoop: {_frames} frames");
    }

    private static void OnGetTime(ref Call call) {
        call.Next();
        if (IsMilestone(++_clock)) _ctx!.Log($"GetTime: {_clock} calls, last {call.Eax}");
    }

    private static bool IsMilestone(long n) {
        while (n % 10 == 0) n /= 10;
        return n == 1;
    }
}
