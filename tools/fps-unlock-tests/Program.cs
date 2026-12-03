// SPDX-License-Identifier: MIT

using Yuta.FfxMods.FpsUnlock;

static void Require(bool condition, string message)
{
    if (!condition)
    {
        throw new InvalidOperationException(message);
    }
}

static (int Ticks, double GameSeconds) Simulate(int achievedFps, double frameDelta, FrameSettings settings)
{
    var director = new FrameDirector();
    int ticks = 0;
    double gameSeconds = 0;

    for (int frame = 0; frame < achievedFps * 10; frame++)
    {
        var decision = director.Next(
            new FrameInput((float)frameDelta, 2, true, false, false),
            settings);

        ticks += decision.Plan.Ticks;
        gameSeconds += decision.GameStep;
        if (decision.Plan.Ticks > 0)
        {
            director.Observe(decision.Plan.Ticks * .002, decision.Plan.Ticks, settings);
        }
    }

    return (ticks, gameSeconds);
}

var cappedSettings = new FrameSettings
{
    Target = FpsTarget.Fixed,
    FixedFps = 144,
    Vsync = VsyncMode.Off,
};
var lowThroughput = Simulate(70, 1.0 / 70, cappedSettings);
Require(Math.Abs(lowThroughput.Ticks - 300) <= 1,
    $"expected 30 world ticks per second at 70 achieved frames per second, got {lowThroughput.Ticks / 10.0}");
Require(Math.Abs(lowThroughput.GameSeconds - 10) < 1e-5,
    $"expected ten seconds of game time, got {lowThroughput.GameSeconds}");

var falseFrameDelta = Simulate(70, 1.0 / 144, cappedSettings);
Require(falseFrameDelta.Ticks is >= 145 and <= 146,
    $"negative control failed to expose a false 144-fps frame delta, got {falseFrameDelta.Ticks}");

Console.WriteLine("PASS: a 144 FPS target with a real 70 FPS update delta preserves stock simulation time.");

var accumulator = new TickAccumulator();
int ran = 0;
double dropped = 0;

// Slack deliberately rounds a nearly whole due tick into the current frame.
// When the per-frame limit then discards it, dropped time must use that same
// rounded tick count so the reached-speed report records the missed work.
for (int frame = 0; frame < 60; frame++)
{
    ran += accumulator.Advance((2 - 5e-7) / 30, 1, 30, .3, 1);
    dropped += accumulator.Dropped;
}

double reachedSpeed = ReachedSpeed.Of(1, ran, dropped);
Require(ran == 60, $"expected 60 executed ticks, got {ran}");
Require(dropped == 60, $"expected 60 dropped ticks, got {dropped}");
Require(accumulator.Carry == 0, $"expected discarded carry to be zero, got {accumulator.Carry}");
Require(reachedSpeed == .5, $"expected reported speed of 0.5x, got {reachedSpeed}");
Require(ReachedSpeed.Short(1, reachedSpeed), "the overlay should report the sustained speed shortfall");

Console.WriteLine("PASS: rounded budget-overrun ticks are counted as dropped work.");

// The UV slide's decisions (mods/fps-unlock/UvSlide.cs).
Require(UvSlide.Scrolling(0, .01f, .02f), "equal steps are a scroll");
Require(UvSlide.Scrolling(.5f, .5f, .5f), "a rest is steady (Moves tells it from a scroll)");
Require(UvSlide.Scrolling(0, -.003f, -.006f), "a scroll backwards is a scroll");
Require(!UvSlide.Scrolling(0, .01f, .03f), "a step that doubles is not a scroll");
Require(!UvSlide.Scrolling(.98f, .99f, .01f), "a wrap (a step of -.98 after +.01) is not slid");
Require(UvSlide.Scrolling(0, 1, 2), "a step of 1 slides");
Require(!UvSlide.Scrolling(0, 9, 18), "a step of 9 is a jump, not a scroll");
Require(!UvSlide.Scrolling(0, 1, 1), "a flip-book that stopped is not a scroll");
Require(UvSlide.Scrolling(0, 1e-6f, 2e-6f), "a tiny equal step is a scroll");

var rest = new UvSlide.Track { X0 = .3f, Y0 = .4f, X1 = .3f, Y1 = .4f, X2 = .3f, Y2 = .4f };
Require(!UvSlide.Moves(rest) && !UvSlide.Slides(rest), "a surface at rest is not written between ticks");
var sliding = new UvSlide.Track { X0 = 0, Y0 = 0, X1 = .01f, Y1 = 0, X2 = .02f, Y2 = 0 };
Require(UvSlide.Moves(sliding) && UvSlide.Slides(sliding), "x scrolling, y at rest: slides");
var (sx, sy) = UvSlide.At(sliding, .5f);
Require(Math.Abs(sx - .015f) < 1e-7f && sy == 0, $"half way between the last two values, got {sx}, {sy}");
var turned = new UvSlide.Track { X0 = 0, Y0 = 0, X1 = .01f, Y1 = 0, X2 = .01f, Y2 = 0 };
Require(!UvSlide.Slides(turned), "a track that stopped (the last step 0 after a step) stays as the tick set it");

// The history: one call a frame, a second call in the frame replaces, a gap clears, a multi-tick frame steps per call.
var t = new UvSlide.Track();
UvSlide.Note(ref t, 1, 10, 1, false);
Require(t is { X0: 1, X1: 1, X2: 1, Stamp: 1 }, "the first value fills the history");
UvSlide.Note(ref t, 2, 20, 2, false);
UvSlide.Note(ref t, 3, 30, 3, false);
Require(t is { X0: 1, X1: 2, X2: 3, Y2: 30 }, $"three frames, three steps, got {t.X0} {t.X1} {t.X2}");
UvSlide.Note(ref t, 3.5f, 35, 3, false);
Require(t is { X0: 1, X1: 2, X2: 3.5f, Stamp: 3 }, "a second call in a single-tick frame replaces the value");
UvSlide.Note(ref t, 9, 90, 7, false);
Require(t is { X0: 9, X1: 9, X2: 9 }, "a gap of frames leaves no history");
UvSlide.Note(ref t, 10, 91, 8, false);
UvSlide.Note(ref t, 11, 92, 9, true);
UvSlide.Note(ref t, 12, 93, 9, true);
Require(t is { X0: 10, X1: 11, X2: 12, Stamp: 9 }, $"each call of a multi-tick frame is a step, got {t.X0} {t.X1} {t.X2}");
Require(UvSlide.Slides(t), "equal steps after a catch-up frame slide again at once");

Console.WriteLine("PASS: the UV slide: scroll, rest, wrap, jump, flip-book, history and multi-tick frames.");
