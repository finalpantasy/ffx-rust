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
