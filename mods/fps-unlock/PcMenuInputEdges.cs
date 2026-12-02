// SPDX-License-Identifier: MIT

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
/// Keeps PC save/load Confirm/Cancel edges which arrived on a skipped Repeat frame.
/// Held/release/repeat state stays in the game's original input manager.
/// </summary>
internal sealed class PcMenuInputEdges {
    private const uint Confirm = 0x20, Cancel = 0x40, Buttons = Confirm | Cancel;
    private uint _state;
    private uint _pending;
    private uint _delivery;
    private bool _polled;
    private bool _inPoll;

    public uint PendingMask => _pending | _delivery;
    public bool HasPolled => _polled;
    public bool InPoll => _inPoll;

    public void Reset() {
        _state = _pending = _delivery = 0;
        _polled = _inPoll = false;
    }

    private bool Context(uint state, bool asyncOn, bool modEnabled) {
        if (!modEnabled || asyncOn || state is not (12 or 13)) {
            Reset();
            return false;
        }
        if (state != _state) {
            Reset();
            _state = state;
        }
        return true;
    }

    public void Observe(uint state, bool asyncOn, bool modEnabled, bool repeat,
        uint current, uint previous) {
        if (!Context(state, asyncOn, modEnabled)) return;
        // A state number alone is not readiness: this same menu must already
        // have reached its original input poll before a skipped edge is kept.
        if (repeat && _polled && !_inPoll) _pending |= current & ~previous & Buttons;
    }

    public bool BeginPoll(uint state, bool asyncOn, bool modEnabled) {
        if (!Context(state, asyncOn, modEnabled)) return false;
        if (_inPoll) {
            // Do not replay an outer poll's pulse into an unexpected nested poll.
            _delivery = 0;
            return false;
        }
        _inPoll = true;
        _delivery = _pending;
        _pending = 0;
        return true;
    }

    public bool Press(uint state, bool asyncOn, bool modEnabled, uint mask, bool nativeResult) {
        if (!Context(state, asyncOn, modEnabled) || !_inPoll || mask is not (Confirm or Cancel))
            return nativeResult;
        bool saved = (_delivery & mask) != 0;
        // Retire even when the original already sees the edge. Leaving it
        // queued in that case would make the next query a second Confirm.
        _delivery &= ~mask;
        bool result = nativeResult || saved;
        if (mask == Cancel && result) Reset();
        return result;
    }

    public void EndPoll(uint state, bool asyncOn, bool modEnabled) {
        if (!Context(state, asyncOn, modEnabled) || !_inPoll) return;
        // The pulse belongs to this one consumer invocation, not the whole
        // outer frame: another catch-up update or prompt cannot inherit it.
        _delivery = 0;
        _inPoll = false;
        _polled = true;
    }
}
