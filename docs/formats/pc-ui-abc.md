# PC UI: the movies' AS3 and the ABC translator

The coverage list and design for the native UI (`docs/rewrite-plan.md`,
"Iggy: native UI, Ruffle goes", 2026-12-09): the 19 movies' ABC is compiled
to Rust at build time by our own translator; the drawing is Iggy's own
(another track). This page has what the movies' AS3 actually uses, measured,
and how each piece maps to Rust. Names below are class and method names from
the movies, as evidence; no code from them.

## The inventory tool

`cargo run --release -p ffx-swf --example abc-inventory` (`FFX_GAME_DIR`
or `--vbf <FFX_Data.vbf>`; `--movie <name.swf>` for one movie in full,
`--locations` for every `Class/method` of a dynamic feature). It reads the
`DoABC` blocks with the `swf` crate (as `ffx_swf::abc` does) and the
`SymbolClass`/`DefineSprite` tags, and per method body runs a linear stack
simulation that types the receiver of each property access: locals from
parameter types, `this`, slot/getter/method return types of the movie's
own classes, `coerce`, `getlex` of a class. An access whose receiver chain
reaches a builtin class is listed under that class; one whose receiver it
cannot type is listed under `?`; a scope lookup it cannot place under
`<global>` (true globals such as `trace`, `parseInt`, plus members reached
through closures or statics of other classes) or `<scope, unresolved>`
(uppercase names: static constants of other classes such as `KEY_F1`,
`ANCHOR_TOP_LEFT`, `JPN`). Branch merges are not modelled, so the per-class
member lists are a lower bound for builtins and contain some timeline
instance names (below); the opcode, class, handler and feature counts are
exact.

Total line (2026-12-09, Steam build):

```
TOTAL 19 movies: 4043 scripts, 4043 classes, 15041 methods (14918 bodies), 224678 ops (90 distinct opcodes), 76 builtin classes, 3 exception handlers, 66 addFrameScript, 85 offered / 20 called external names
```

("76 builtin classes" counts every non-movie name the tool saw as a class,
including the `[expr]` receivers of the movies' own classes when they were
typed but the name was runtime; the real Flash/AS3 set is the 33 below.)

## Per movie

| Movie | Classes | Methods | Ops | Distinct ops | Frame scripts | Timeline | Dynamic features |
|---|---|---|---|---|---|---|---|
| `autobattle`, `autobattle_disable`, `enemy_0`, `enemy_1`, `invincible`, `freecamera`, `time_stop` | 0 | 0 | 0 | 0 | 0 | 1 frame, no sprites | none: no ABC at all |
| `box`, `box_kr`, `box_ch` | 2 | 12 | 154 | 23 | 2 | 30 frames, 7 sprites, 1 label | none (2 dynamic classes) |
| `chocobo` | 1 | 4 | 45 | 12 | 1 | 70 frames, 9 sprites | none |
| `speed_2`, `speed_4` | 1 | 6 | 69 | 16 | 1 | 1 frame, 2 sprites | none |
| `openingscreen` | 143 | 486 | 6,565 | 66 | 2 | 263 frames, 150 sprites | 4 closures, 2 activations, 13 runtime names |
| `pausemenu` | 123 | 598 | 9,942 | 81 | 2 | 1 frame, 107 sprites, 4 labels | 6 closures, 3 activations, 8 for-in, 87 runtime names |
| `saveload_jp` / `_kr` / `_ch` | 902 / 755 / 862 | 3,265 / 2,824 / 3,145 | 47,605 / 42,313 / 46,165 | 90 | 10 | 1 frame, 890 / 743 / 850 sprites, 59 labels | 15 closures, 11 activations, 12 for-in, 236 runtime names, the only `try` |
| `escmenu` | 1,249 | 4,671 | 71,443 | 87 | 23 | 1 frame, 1,239 sprites, 144 labels | 17 closures, 12 activations, 12 for-in, 495 runtime names |

Seven of the 19 movies have no AS3: they are a timeline only. Most classes
are code-less: 2,789 one-frame sprites bound to direct `MovieClip`
subclasses, mostly the bitmap glyphs of the text (`32_s` .. `12416_s`,
`36_kr`, `36_ch`: the character code and the language), looked up by name
through `getDefinitionByName` (20 call sites). Of the 4,043 classes, 3,879
are dynamic (the Flash IDE's timeline classes), 19 are interfaces
(`commen_script.IContainer`, `IContainerItem`, `IDisposable` ...).

`pausemenu`, `saveload_*` and `escmenu` share one framework: packages
`commen_script` (`Screen`, `Panel`, `Container`, `Environment`, `Input`,
`MouseHandler`, `Bind`, `ClipLoader`) and `components` (`Button`, `List`,
`ListItemBase`, `Scrollbar`, `Spinner*`, `BitmapTextField`,
`ScrollingTextField`, `KeyBindingList`). Translating it once covers most of
the three.

`SymbolClass` bindings worth noting: `escmenu` binds `mainscreen extends
Main`, `EscScreen extends EscPage`, the pages (`homePageMC`,
`videoPageMC` ... `extends commen_script.Screen`), the widgets
(`escButton extends components.Button`, `list extends components.List`,
`ScrollBar extends components.Scrollbar`, `bar extends components.Bar`, 101
frames) and the timelines of the button states (`Menus_X_fla.escButtonMC_26`,
75 frames, 56-argument `addFrameScript`: a stop on every state frame).
`box` binds `BOX_fla.MainTimeline` (document) and `BOX_fla.Symbol1_1`.

## Opcodes (all 19 movies, 90 distinct)

| Opcode | Count | Opcode | Count | Opcode | Count |
|---|---|---|---|---|---|
| PushScope | 43,012 | GetLex | 42,481 | PopScope | 28,129 |
| GetLocal | 27,448 | ReturnVoid | 14,431 | InitProperty | 5,705 |
| GetProperty | 4,799 | PushByte | 4,192 | GetScopeObject | 4,119 |
| NewClass | 4,043 | ConstructSuper | 4,024 | PushString | 3,836 |
| CallPropVoid | 3,393 | SetProperty | 3,235 | FindPropStrict | 3,207 |
| FindProperty | 2,925 | SetLocal | 2,916 | Jump | 2,442 |
| Add | 2,195 | CallProperty | 2,123 | IfFalse | 1,051 |
| PushNull | 1,039 | ConvertD | 1,037 | Dup | 880 |
| Label | 851 | ReturnValue | 786 | Coerce | 616 |
| IfEq | 545 | IfStrictNe | 538 | AsTypeLate | 526 |
| PushFalse | 524 | IfNe | 481 | PushShort | 463 |
| Kill | 437 | PushTrue | 428 | CoerceS | 426 |
| Subtract | 378 | Pop | 376 | Equals | 364 |
| Not | 307 | Multiply | 281 | ConstructProp | 259 |
| IfTrue | 225 | ConvertB | 207 | Divide | 202 |
| IfNgt | 183 | PushNaN | 181 | Modulo | 180 |
| Decrement | 151 | SetSlot | 151 | PushDouble | 146 |
| CallSuperVoid | 145 | IfLt | 136 | NewArray | 136 |
| GetSlot | 135 | ConvertI | 109 | Increment | 105 |
| LookupSwitch | 105 | IfNlt | 84 | Negate | 79 |
| IncLocalI | 78 | NewObject | 74 | NewFunction | 72 |
| CoerceA | 64 | NewActivation | 50 | GreaterThan | 42 |
| LessThan | 39 | Construct | 35 | HasNext2 | 28 |
| NextName | 28 | IncrementI | 27 | IfGe | 25 |
| IfNge | 24 | Call | 20 | CallSuper | 19 |
| IfGt | 19 | DecrementI | 17 | IfNle | 16 |
| LShift | 16 | DeleteProperty | 10 | GetGlobalScope | 10 |
| BitOr | 8 | LessEquals | 8 | PushInt | 8 |
| RShift | 8 | TypeOf | 8 | IsTypeLate | 6 |
| GreaterEquals | 5 | NewCatch | 3 | Swap | 3 |

Not used anywhere: `throw`, `pushwith` (`with`), every E4X op
(`getdescendants`, `dxns`, `esc_x*`, `checkfilter`), `applytype`
(`Vector.<T>`), the domain-memory ops (`li*`/`si*`/`sxi*`), `pushnamespace`,
`in`, `instanceof`, `callmethod`/`callstatic`, `getglobalslot`,
`hasnext`/`nextvalue` (only `hasnext2` + `nextname`: for-in, no for-each),
`bitand`/`bitxor`/`bitnot`/`urshift`, `pushuint`, `addi`/`subtracti`/
`multiplyi`, `coerce_i/u/d/b/o`, `convert_s/u/o`. Half of the volume
(`pushscope`/`getlex`/`popscope`/`newclass`/`getscopeobject`) is the
compiler's class-creation boilerplate in the 4,043 script initializers:
the translator replaces it with a static class table and emits no code for
it.

## Builtins used (by class, members seen)

| Class | Members |
|---|---|
| `flash.display.MovieClip` (and inherited through it from `Sprite`, `DisplayObjectContainer`, `InteractiveObject`, `DisplayObject`) | `addFrameScript`, `gotoAndPlay` (191), `gotoAndStop`, `stop` (204), `framesLoaded`, `addChild`, `addChildAt`, `removeChild`, `removeChildAt`, `getChildAt`, `getChildByName`, `numChildren`, `parent` (403), `stage`, `name`, `visible` (322), `x`, `y`, `width`, `height`, `scaleX`, `scaleY`, `alpha`, `mask`, `filters`, `getBounds`, `hitTestPoint`, `mouseEnabled`, `mouseChildren`, `mouseX`, `mouseY`, `addEventListener`, `removeEventListener`, `hasEventListener`, `dispatchEvent` |
| `flash.events.EventDispatcher` | `addEventListener`, `removeEventListener`, `dispatchEvent` (subclassed by 6 movie classes) |
| `flash.events.Event` | `ENTER_FRAME` (103), `ADDED_TO_STAGE`, `COMPLETE`, `type`, `bubbles`, `cancelable` (subclassed: custom events) |
| `flash.events.MouseEvent` | `CLICK`, `MOUSE_DOWN/UP/MOVE/OUT/OVER/WHEEL`, `ROLL_OVER/OUT`, `currentTarget`, `delta` |
| `flash.events.KeyboardEvent`, `flash.ui.Keyboard` | `KEY_DOWN`, `KEY_UP`, `keyCode`; `UP/DOWN/LEFT/RIGHT/SPACE/ESCAPE/DELETE/INSERT/CAPS_LOCK`, `capsLock` |
| `flash.events.TimerEvent`, `flash.utils.Timer` | `TIMER`, `updateAfterEvent`; `new`, `delay`, `start`, `stop` |
| `flash.events.IOErrorEvent`, `flash.display.Loader`, `flash.net.URLRequest` | `IO_ERROR`; `new Loader`, `new URLRequest` (5 each: `ClipLoader/load`) |
| `flash.utils` functions | `getTimer` (84), `setTimeout` (28), `clearTimeout` (16), `getDefinitionByName` (20) |
| `flash.external.ExternalInterface` | `addCallback` (85 sites), `call` (29 sites) |
| `flash.text.TextField`, `TextFormat`, `TextFieldAutoSize` | `new TextField` (4), `text`, `htmlText`, `textColor`, `textWidth`, `defaultTextFormat`, `autoSize`, `selectable`, `type`, geometry; `new TextFormat`; `NONE` |
| `flash.filters.ColorMatrixFilter` | `new` (12), through `filters` |
| `flash.geom` | `Point` (`x`, `y`), `Rectangle` (`new`), `ColorTransform` (`color`), `Transform` (`colorTransform`) |
| `flash.ui.Mouse` | `hide`, `show` |
| `Math` | `abs`, `max` |
| `String` | `charCodeAt`, `indexOf`, `slice`, `split`, `substr`, `toLowerCase`, `toUpperCase`, `length` |
| `Array` | literals (136), `new`, `push`, `concat`, `splice`, `length`, `[i]` |
| `Number`, `int`, `Boolean`, `Object`, `Function`, `Class` | `Number.toString`, `Function.call`, conversions, object literals (74) |
| globals | `trace` (183), `parseInt`, `Infinity`, `undefined` |

Not used: `Graphics` (no vector drawing from code), `BitmapData`/`Bitmap`
from code, `Stage` members beyond `stage` itself (unknown: the members read
on `stage` are not typed by the tool), `Vector`, `XML`, `Dictionary`
(`dictionary` appears only as a movie field name), `RegExp`, `Date`,
`SharedObject`, sound, `prototype`.

Some names the tool lists under `MovieClip` are not Flash API: `bgbgbg`,
`bgbgbgunderline`, `textbox`, `text1`, `cho`, `resizeBg` are timeline
instance names (children placed by `PlaceObject`) read as properties of a
dynamic timeline class (`BOX_fla.MainTimeline` reads `textbox`, `bgbgbg`).
`trace` (92) is a global the tool attributes to the superclass.

## Dynamic features (all movies)

| Feature | Uses | Where (examples) |
|---|---|---|
| runtime property names `o[e]` | 1,155 get, 138 set, 10 delete | `BitmapTextField/text`, `BitmapTextField/realizeAlign`, `Screen/NotifyInputChange`, `MouseHandler/getNextChildHandler`, `Bind/movie` |
| dynamic classes (not sealed) | 3,879 classes | every IDE timeline class |
| closures (`newfunction`) | 72 | `BitmapTextField/animate`, `ClipLoader/load`, `Container/BatchUpdateListItems` |
| activations (`newactivation`) | 50 | the same methods: closures capture locals |
| for-in (`hasnext2`/`nextname`) | 28 ops in 12 methods per framework movie | `Bind/movie`, `Button/realizeStyle`, `ClipLoader/load$closure` |
| late type tests (`astypelate`, `istypelate`) | 532 | frame scripts of every button timeline (`ArrowButtonLMC_62/frame1`) |
| call/construct of a value | 20 / 35 | `Environment/NotifyResolutionChange`, `Input/handle`; `Environment/instance`, `Bind/movie` |
| `delete o[e]` | 10 | `Screen/Remove` |
| `typeof` | 8 | `Button/realizeStyle`, `ListItemBase/realizeStyle` |
| exception handlers | 3 | `SaveLoadItem/onLoaded` `catch (Error)` in each `saveload_*` |
| namespace-set lookups | 523 | ordinary unqualified names; resolved at translation time |
| `with`, E4X, `throw`, `Vector`, namespaces at run time | 0 | |

## Design

### Values

```rust
enum Value { Undefined, Null, Bool(bool), Int(i32), Number(f64), Str(AsStr), Object(ObjRef) }
```

`Int` is a fast path only: AS3 has one numeric value space (`int`,
`uint`, `Number`), so `Int(3) == Number(3.0)` and arithmetic follows
ECMA-262 3rd ed. (`Add` concatenates when either side is a string or an
object whose default value is one). `uint` (no `pushuint`, no
`convert_u`) is stored as `Number`. `ConvertI` (109) is ToInt32;
`ConvertD` (1,037) ToNumber; `Modulo` is `f64 %`. Number to string must be
ECMAScript's shortest round-trip form (`1e21`, `-0` -> `"0"`); Rust's
`Display` differs, so the runtime carries its own (from the ECMA algorithm;
`ryu` gives the digits). `AsStr` is UTF-16 (`Rc<[u16]>`), because
`charCodeAt`, `slice`, `substr`, `indexOf` count UTF-16 units and the
glyph lookup (`BitmapTextField`) builds `"<code>_s"` names from
`charCodeAt`.

### Objects, classes, lookup

`ObjRef` is a `u32` handle into a per-movie arena:
`Object { class: ClassId, slots: Box<[Value]>, dynamic: Option<Map<AsStr, Value>>, native: Native }`.
`Native` carries the builtin part (`MovieClip` display node, `TextField`,
`Array` storage, `Function` closure, `Timer`, `Event` fields ...).
Collection is a mark-sweep at tick boundaries only (roots: the stage tree,
class statics, timers, timeouts, listeners, the `addCallback` table), so
generated code never holds a root across a collection and needs no stack
maps.

Classes become a static table generated per movie: name, super, slot
layout, method table (vtable by trait index), static slots, the bound
symbol id, `is_dynamic`, interfaces. Lookups:

- Receiver type known at translation time (a movie class or a builtin) and
  the name a sealed trait: direct slot index or direct call. The tool's
  stack typing shows this is the common case in the framework classes.
- Otherwise: a runtime lookup by name: trait hash of the class chain (a
  generated `match` on the name), then the object's `dynamic` map (timeline
  instance names such as `textbox`), then the builtin's native properties.
  No `prototype` use was found, so no prototype chain beyond class traits
  (Object/Function prototypes only for `toString`, `call`).
- `o[e]` (`MultinameL`, 1,303 uses): `Array` index when `o` is an `Array`
  and `e` a number, else ToString(`e`) and the lookup above.
- `findpropstrict`/`getlex` are resolved statically against the lexical
  scope (no `with` anywhere): own traits, outer class statics, script
  globals, builtins. A name none of those define is a dynamic property of
  `this` (timeline children) and falls back to the runtime lookup.

Timeline classes (`addFrameScript`, 66 sites; 2-56 arguments) register
frame methods with the runtime's `MovieClip`, which runs them in Flash's
order on frame entry. `astypelate`/`istypelate` are a class-id chain test.

### Methods, closures, exceptions

Each method body becomes `fn(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value>`.
The translator turns the stack into Rust locals (the ABC verifier
guarantees fixed stack depth per offset), the branches into a
`loop { match block { .. } }` state machine (or structured control flow
where the CFG is reducible, which compiler output is), and `lookupswitch`
(105) into `match`. A method with `newactivation` (50) keeps its captured
locals in an activation object (`getslot`/`setslot` on it); a closure is a
`Function` object holding the method id and its scope chain. `call`/
`construct` on values go through `rt.call(value, this, args)`.

`throw` never appears; errors come only from the runtime (null receiver
TypeError #1009, missing callback). `AsResult = Result<Value, AsError>`,
`?` at every call; the 3 `catch (Error)` blocks become `match`. What Iggy
does with an uncaught error in a callback or a frame script is unknown;
the first guess is: abandon that handler, log, keep ticking.

### Runtime library (`ffx-ui-rt`, new crate)

Only the API above: the display list (`MovieClip`/`Sprite` with the
timeline: `PlaceObject`/`RemoveObject` per frame, frame labels, `stop`,
`gotoAndPlay/Stop`, `addFrameScript`), `TextField` (text, `htmlText`, color,
auto-size: 4 created from code, the rest placed on timelines), filters
(`ColorMatrixFilter`), `ColorTransform`, `Point`/`Rectangle`, events with
capture/bubble for mouse events and the frame events (`ENTER_FRAME`,
`ADDED_TO_STAGE`), `Timer`/`setTimeout`/`getTimer` on the tick clock (not
wall time: deterministic, as the Ruffle fork's `getTimer`), `Loader` (what
`ClipLoader/load` loads under Iggy is unknown), `Keyboard`, `Mouse`,
`String`/`Array`/`Math`/`Number` members listed above, and
`ExternalInterface`: `addCallback` fills a name -> function table that the
host calls for `IggyPlayerCallFunctionRS`, and `call` goes to the game's
callback (`IggyMenuManager_callback_00a260f0`, the same interface as
`stage::Answers::live`). The drawing reads the display list; its
rasterizer is the port of Iggy's player side (the other track).

### Build: generated from the player's files, never in git

A `build.rs` in `ffx-ui-native` reads the movies from `FFX_GAME_DIR`'s
`FFX_Data.vbf` (through `ffx_swf::flash_movies` and the `swf` crate) and
writes the generated Rust to `OUT_DIR`, `include!`d by the crate. Nothing
generated is in the source tree, so no game code reaches git, and the
build reruns when the archive changes (`rerun-if-changed`). Without
`FFX_GAME_DIR` the crate builds with an empty registry: every movie falls
back to Ruffle (while it exists), and CI without the game still compiles
the translator and runtime and runs their unit tests on hand-written ABC.
The translator is a library in `ffx-swf` (or its own crate) so its output
can also be dumped to a git-ignored directory for review. The released
binary would contain code derived from the game's AS3: whether that may be
shipped is an open question below.

### Switching a movie between Ruffle and native

One trait, `UiPlayer` (`call`, `tick`, `dispatch_mouse`, `set_display_size`,
`draw`), implemented by the Ruffle stage and the native player. The host's
Iggy layer picks per movie at creation: `FFX_UI_NATIVE=box,chocobo` (or
`all` / `none`) overrides a built-in default list that grows as each movie
passes its gate. A movie missing from the generated registry is Ruffle.
The gate per movie: the iggy-* replays within the spread between two
original runs (the plan's rule); then the next movie flips by default.

### Milestones

1. `box`, `box_kr`, `box_ch`: 23 opcodes, 2 classes, a 30-frame timeline,
   `addFrameScript`, `gotoAndPlay`, timeline children by name (`textbox`,
   `bgbgbg`), `TextField.text`/`textWidth`/`width`, `addCallback("OnPlay")`,
   `call("Hide")`. Proves the translator end to end, the class table, the
   dynamic property fallback and the timeline. Gate: iggy-hud's tip.
2. The seven code-less icons and `speed_2`/`speed_4` (`visible`, `OnEnable`
   / `OnDisable`) and `chocobo` (70 frames, `stop`): timeline playback
   only. Gate: iggy-hud, event-besaid.
3. `openingscreen`: 66 opcodes, 143 classes, closures, `getLocByStr` /
   `getFontBitmapSuffix` answers, `Finish`. Gate: boot, menu-browse.
4. The shared framework (`commen_script`, `components`) with `pausemenu`
   (81 opcodes): for-in, events with bubbling, timers, `Mouse`, input
   routing. Gate: a pause replay (none recorded yet: one is needed).
5. `saveload_jp`/`_kr`/`_ch`: 90 opcodes (the full set), the only
   `try`/`catch`, `Loader`, list scrolling. Gate: menu-save, iggy-lang-kr/ch.
6. `escmenu`: 1,249 classes, 71k ops, every settings page. Gate: iggy-menus
   (all pages), iggy-lang-kr/ch.
7. Remove the switch and the Ruffle dependency.

### Risks

1. **Iggy's own semantics where Flash leaves room**: the order of frame
   scripts, constructors and `ENTER_FRAME`/`ADDED_TO_STAGE` on a frame;
   for-in order (12 methods: `Bind/movie`, `Button/realizeStyle`); number
   formatting; what an uncaught error does. Ruffle follows Flash; the
   replays are against Iggy. Each has to be read from `iggy_w32.dll`'s
   behaviour (call logs, replays) rather than assumed.
2. **The dynamic object model is not optional**: 1,303 runtime-name
   accesses and 3,879 dynamic classes (timeline children by name) mean
   every object needs the slow path; the fast path is an optimisation the
   static typing earns per site.
3. **Size and build time**: 225k ops (escmenu 71k) of generated Rust; the
   glyph classes (2,789) must be table entries, not code, and the
   class-creation boilerplate must be dropped, or the crate's compile time
   grows past what the edit loop can bear. The estimate is unknown until
   milestone 1 measures generated lines per op.

### Unknown

- What `ClipLoader/load` loads under Iggy (`Loader` + `URLRequest`): the
  save thumbnails (`m<n>`) or nothing.
- The `stage` members the movies read (the tool cannot type them).
- Iggy's behaviour on uncaught AS3 errors and its for-in order.
- Where the 4 `new TextField` sites are and whether any is drawn.

## Milestone 1a: translator and runtime for `box*` (2026-12-09)

Built (drawing not hooked up, `ffx-host` untouched):

- `crates/ffx-ui-abc`: the translator, its own crate so a build script can
  use it without compiling Ruffle's player (it depends on Ruffle's `swf`
  reader only, same rev, so no second copy). Per method: decode with byte
  offsets, split into blocks at branch targets, propagate the stack depth,
  emit one Rust local per stack slot and per AS3 local, and a
  `loop { match bb { .. } }` state machine when there is more than one
  block (straight code otherwise). The 23 `box*` opcodes plus a few
  neighbours (`Pop`, `Swap`, `Jump`, `IfTrue/False`, push constants,
  `CallProperty`, `ReturnValue`, `ConvertI/D`, `Subtract`, `Multiply`);
  anything else, runtime multinames, `arguments`/rest, exception handlers,
  getters/setters and static methods are an `Unsupported` error naming the
  method. Timelines, `SymbolClass`, shape/text/bitmap bounds, `DefineEditText`
  and the fields' fonts' advances become static tables.
- `crates/ffx-ui-rt`: `Value`, an arena of objects (no collection yet:
  milestone 1 allocates a few hundred objects per tip), class table with
  slot layout and method lookup, the by-name fallback (traits, builtin
  natives, dynamic properties), scope-chain `findproperty`, the display
  list with timelines (place/move/remove per frame, rewind keeps an object
  when character and placing frame match, labels, `addFrameScript`,
  `gotoAndPlay/Stop`, `play/stop`), `width` get/set (Ruffle's `set_width`
  formula, scale through percent, rotation through degrees), `TextField`
  `text`/`htmlText`/`textWidth`, `ExternalInterface.addCallback/call`.
  Ticks only when the host ticks.
- `crates/ffx-ui-native`: `build.rs` translates `box.swf`, `box_kr.swf`,
  `box_ch.swf` from `FFX_GAME_DIR`'s archive into `OUT_DIR`
  (`FFX_UI_DUMP=<dir>` also writes them out for review); empty registry
  without the game.
- `ffx-swf`: `Stage::display_list` (Ruffle's tree through the public
  `focus_tracker` re-exports) and the example `ui-native-compare`.

`textWidth` source: the field's font's `DefineFont3` advances, scaled by
size / 20480 and truncated to the twip per glyph (device text: rounded to
the pixel, kerning applied), the widest line; the size and kerning come
from the initial HTML's first `<font>` (`size="32"` in all three movies,
not the tag's height). This is Flash's rule as Ruffle's `font_like.rs`
implements it; Iggy's own glyph layout in `FFX.exe` is the drawing track's
to recover, and may differ.

Check: `ui-native-compare` plays each movie natively and under Ruffle with
`TipSystem::PlayTip`'s sequence (one tick, `OnPlay(0, tip)`,
`IggyPlayerGotoFrameRS(0, 0)`, ticks until 2 after `Hide`) and compares
after every step the tree (paths, ids, depths, names, matrices bit for
bit, widths, clip frames), text and `textWidth`, and the outbound calls:

```
box.swf "Turbo x2": 42 steps compared, Hide at tick Some(37) native / Some(37) Ruffle, 0 differences, 0 native errors
box.swf "Auto-Battle: on. Press the button again to turn it off.": 96 steps compared, Hide at tick Some(91) native / Some(91) Ruffle, 0 differences, 0 native errors
box_kr.swf "Turbo x2": 40 steps compared, Hide at tick Some(35) native / Some(35) Ruffle, 0 differences, 0 native errors
box_kr.swf "자동 전투 ON": 44 steps compared, Hide at tick Some(39) native / Some(39) Ruffle, 0 differences, 0 native errors
box_ch.swf "Turbo x2": 40 steps compared, Hide at tick Some(35) native / Some(35) Ruffle, 0 differences, 0 native errors
box_ch.swf "自动战斗 ON": 38 steps compared, Hide at tick Some(33) native / Some(33) Ruffle, 0 differences, 0 native errors
TOTAL: 0 differences
```

Measured: 154 ops per movie -> 284 lines of method code, **1.84 lines per
op** (one statement per op; tables excluded). Source per movie 100-194 KB,
nearly all the font advance table (7,646 glyphs in `box.swf`). Build time
added: `ffx-ui-native` 8.2 s debug / 8.0 s release from clean with the game
(translation 1.4 s of it, mostly reading the archive), 1.7 s without. At
1.84 lines/op, `escmenu` (71k ops) would be about 130k lines: worth
splitting per class into modules and deduplicating fonts shared between
movies before milestone 6.

Iggy-vs-Flash points found (Ruffle = Flash here; each needs the
`iggy-hud` replay to settle):

1. **A goto from a frame script holds the playhead for the next tick.**
   `frame17` loops with `gotoAndPlay("FullDisplayStart")` (frame 16);
   Ruffle shows frame 16 on two consecutive ticks per loop (it queues
   the goto until the script ends), so a tip stays up `2 * floor(textWidth / 30)`
   ticks in the loop, not `floor(textWidth / 30)`. Without the hold the
   native player called `Hide` 3 ticks early for "Turbo x2" and 31 for the
   long tip. The runtime follows Ruffle (`Clip::skip`); the tip's on-screen
   duration in an `iggy-hud` original run decides which Iggy does.
2. `textWidth` rounding and kerning (above): Iggy's layout code not read yet.
3. The text's format after `text = ` is the initial HTML's (size 32,
   kerning on), as Flash keeps the first character's format.

Milestone 1b (drawing hookup) needs: the `UiPlayer` trait over Ruffle's
`Stage` and `ffx_ui_rt::Rt` with the per-movie `FFX_UI_NATIVE` switch in
the host's Iggy layer; color transforms and filters carried in
`FrameTag::Place` (not extracted yet: alpha fades are invisible to this
comparison) and the clip depth / visibility; shape and glyph geometry
(only bounds are tabled now) for the Iggy-draw rasterizer; and the
`iggy-hud` gate run.

## Milestone 2: the icons, `speed_2`/`speed_4`, `chocobo` (2026-12-09)

Built (no drawing, `ffx-host` untouched):

- **Timeline fields.** `FrameTag::Place` carries `Fields`: matrix, colour
  transform (`Fixed8` multipliers and additive terms, raw), ratio, blend
  mode, visibility (emitted only for SWF 11 and later, as Flash and Ruffle
  read the flag), filters (`Filter`: drop shadow, blur, glow, bevel, colour
  matrix, raw fixed-point values; any other kind is `Unsupported`) and clip
  depth. The display objects keep them; `Node` reports them.
- **Place semantics** follow Ruffle's `apply_place_object` and
  `goto_place_object`: a modify sets only the fields the tag carries, and
  nothing on an object a script has transformed; name and clip depth are
  set by the first placement only; a replace keeps the object (a shape or
  morph shape takes the new character, a clip or text field keeps its own)
  and moves its placing frame, and creates nothing when the depth is empty
  (1a removed and re-created it). A rewind merges the tags up to the
  target, and a placement's missing fields take their defaults, all but
  visibility, which persists.
- **AS3:** `visible` and `alpha` get/set (`alpha` sets the `Fixed8` alpha
  multiplier, truncated, and marks the object script-transformed).
- `ffx-ui-native` now translates the 13 movies: `box*`, the seven
  code-less icons, `speed_2`, `speed_4` (6 methods, 69 ops each:
  `addCallback("OnEnable"/"OnDisable")`, the `LogoNormal`/`LogoDisable`
  children's `visible`) and `chocobo` (4 methods, 45 ops; its morph
  shapes tabled, below). Translation of all 13: 1.5 s.

Fields the movies use (tags carrying them): `box.swf` 32 colour
transforms (the tip's fades), 2 clip depths (masks), 1 blend mode, 1
filter; `chocobo.swf` 10 colour transforms, 10 ratios (morph shapes), 8
filters, 1 replace; the icons and `speed_*` none.

Check: `ui-native-compare` now compares, after every step, the colour
transform, clip depth, visibility, blend mode, ratio and filters too
(filters as the `swf` crate's `Debug`, which Ruffle's render filters wrap).
Sequences: `box*` as before; the icons as `IconPanel_showIcon` (created,
the first tick, then 30 ticks); `speed_2`/`speed_4`: 3 ticks, `OnEnable()`,
20 ticks, `OnDisable()`, 20 ticks, `OnEnable()` twice with 5 ticks between,
`OnDisable()` twice, 5 ticks; `chocobo`: 160 ticks (70 frames, a `stop`).
No Iggy call log of `iggy-hud` or `event-besaid` was found on this machine,
so the sequences come from "Iggy calls" in `pc-ui.md` (the game calls
`OnEnable()` / `OnDisable()` with no arguments and never calls
`GotoFrameRS` on these screens).

```
box.swf "Turbo x2": 42 steps compared, Hide at tick Some(37) native / Some(37) Ruffle, 0 differences, 0 native errors
box.swf "Auto-Battle: on. Press the button again to turn it off.": 96 steps compared, Hide at tick Some(91) native / Some(91) Ruffle, 0 differences, 0 native errors
box_kr.swf "Turbo x2": 40 steps compared, Hide at tick Some(35) native / Some(35) Ruffle, 0 differences, 0 native errors
box_kr.swf "자동 전투 ON": 44 steps compared, Hide at tick Some(39) native / Some(39) Ruffle, 0 differences, 0 native errors
box_ch.swf "Turbo x2": 40 steps compared, Hide at tick Some(35) native / Some(35) Ruffle, 0 differences, 0 native errors
box_ch.swf "自动战斗 ON": 38 steps compared, Hide at tick Some(33) native / Some(33) Ruffle, 0 differences, 0 native errors
autobattle.swf shown: 31 steps compared, 0 differences, 0 native errors
autobattle_disable.swf shown: 31 steps compared, 0 differences, 0 native errors
enemy_0.swf shown: 31 steps compared, 0 differences, 0 native errors
enemy_1.swf shown: 31 steps compared, 0 differences, 0 native errors
invincible.swf shown: 31 steps compared, 0 differences, 0 native errors
freecamera.swf shown: 31 steps compared, 0 differences, 0 native errors
time_stop.swf shown: 31 steps compared, 0 differences, 0 native errors
speed_2.swf OnEnable/OnDisable: 65 steps compared, 0 differences, 0 native errors
speed_4.swf OnEnable/OnDisable: 65 steps compared, 0 differences, 0 native errors
chocobo.swf autosave: 161 steps compared, 0 differences, 0 native errors
TOTAL: 0 differences
```

**Morph shapes.** `chocobo`'s bird is two `DefineMorphShape`s (ratios
on 10 tags, one replace from character 12 to 17). They are tabled as
`MorphDef`: the declared start and end shape and edge bounds, the fill
styles (solid, gradient with its `Fixed16` matrix, records and focal
point, bitmap) and line styles (width, fill, caps, join and miter limit,
scale/hint/close flags) in (start, end) pairs, and both shapes' records
(`ShapeRecord`: style change with move-to and style indices, line, curve;
twips). That is what the drawing port needs.

Two kinds of bounds, as Ruffle has them:

- `width` (and any script bounds, a parent's included) uses the
  declared **start** shape bounds whatever the ratio (`self_bounds` with
  `BoundsMode::Script`). The first run measured the interpolated shape
  instead and differed on 160 steps (`@2` stayed 46 px in Ruffle while
  the native width shrank to 33.2 px).
- The drawing's bounds at a ratio (`MorphDef::bounds`, from
  `records_at`) follow `build_morph_frame` and `calculate_shape_bounds`:
  points lerped in `f32` with `b = ratio / 65535`, rounded to the twip; a
  line paired with a curve becomes a curve with its control at the
  line's midpoint (integer halving); when only the end side has a style
  change, Ruffle advances the end pen by the start's edge (kept). Curve
  bounds come from `quadratic_curve_bounds` called with the anchor as the
  start point, so a curve adds the anchor-control midpoint, not the apex,
  converted through pixels and truncated back to twips. A unit test
  (`morph_bounds`) pins the three cases. Nothing in the comparison reads
  these bounds yet (Ruffle's engine bounds are not probed); they are for
  milestone 1b's drawing.

Iggy-vs-Flash questions added (each for an original run's Iggy log):

1. Does Iggy read `PlaceObject3`'s visibility flag in a SWF older than 11,
   and does it persist through a rewind as in Flash?
2. Does a replace on an empty depth create the object under Iggy (Flash
   and Ruffle: no)?
3. `speed_*` with `OnEnable()` twice or `OnDisable()` twice: the game's
   `SpdCtrl_Tick` may never do this; the Iggy log would show.
4. A morph's `width` under Iggy: the start bounds (Flash) or the shape
   at the ratio? `chocobo`'s AS3 never asks, so it only matters to
   later movies.

Next: milestone 3, `openingscreen` (66 opcodes, 143 classes, closures,
the `getLocByStr`/`getFontBitmapSuffix` answers, `Finish`). Milestone 1b (the `UiPlayer` switch and
drawing) can take all 13 movies now.

## Milestone 3: `openingscreen` (in progress, 2026-12-09)

Translator work list from `cargo run -p ffx-ui-abc --example abc-survey --
openingscreen.swf` (every refused feature, not only the first): before this
step 34 kinds (Coerce 21, ConstructProp 13, runtime names 13, getters 12,
setters 10, IncLocalI 5, the `if*` compare branches, NewFunction 4,
NewActivation 2, Get/SetSlot, NewArray/NewObject, Construct, AsTypeLate,
IsTypeLate, PushDouble/PushNaN, one `arguments` method, 4 static methods).

Added:

- Translator: every compare branch (`ifeq` ... `ifstrictne`), `coerce`,
  `coerce_s`, `convert_b/s`, `not`, `negate`, `increment`/`decrement`,
  `inclocal_i`/`declocal_i`, `typeof`, `equals`, `strictequals`, the four
  relational ops, `modulo`, `astypelate`/`istypelate`, `pushdouble`,
  `pushnan`, `newarray`, `newobject`, `construct`, `constructprop`,
  `getslot`/`setslot`, `newactivation` (the body's slot traits become the
  activation's layout), `newfunction` (the method is translated after the
  classes; the closure carries `scope.clone()`), `arguments`/`...rest` as an
  `Array` local, `o[e]` (`MultinameL`) through `rt.key` and the by-name path,
  instance getters/setters and static methods (`ClassDef::getters`,
  `setters`, `statics`).
- Runtime (`ffx-ui-rt/src/lang.rs`): `Plain`, `Array`, `Function` (scope
  chain handed to the callee through `take_closure_scope`, which every
  generated method calls first) and `Activation` objects; ECMA-262 3rd ed.
  `==`, `===`, `<`, `<=`, `>=`; `is`/`as` over the class chain and the
  builtin display classes; `new` of a non-display movie class, `Object`,
  `Array`; `Array` `length`/index/`push`/`pop`/`join`/`indexOf`.

The survey now lists nothing for `openingscreen`'s ABC.
Iggy-vs-Flash questions added: a getter reached through a scope lookup
(`getlex`) runs once in Flash; the runtime's `find_prop` + `get_prop` runs
it twice (harmless for `Tween`'s pure getters, to fix before any getter with
side effects).

### Milestone 3, second step: `openingscreen` native

`openingscreen.swf` is in `NATIVE`. Generated: 486 methods, 6,565 ops,
11,182 lines of method code (1.70 lines/op), 519,090 bytes of source;
translating all 14 movies takes 1.5 s in the build script, and an
incremental release build of `ui-native-compare` after a runtime change
23-24 s.

Runtime added for it:

- Scripts initialize as AVM2 does: the last script at load, every other
  one when one of its names is first looked up (`MovieDef::scripts` now
  carries each script's trait names; the global object answers those
  names from load). Before this, script order gave `Linear`/`Tween`/
  `BitmapTextField` ReferenceErrors.
- A getter reached through `getlex` runs once (`has_prop` for the scope
  search does not call it).
- Globals `getDefinitionByName`, `getTimer` (sum of tick times,
  1000 / frame rate each, the Ruffle fork's deterministic clock), `int`,
  `uint`, `String`, `Number`, `Boolean`; `Class`, `Event` (`ENTER_FRAME`,
  `COMPLETE`); `new` of a symbol-bound display class (the glyphs);
  `addChild`, `getChildAt`, `removeChildAt`, `numChildren`, `height`,
  `scaleX`/`scaleY`; the `String` methods (`charCodeAt`, `charAt`,
  `indexOf`, `lastIndexOf`, `substr`, `substring`, `slice`, case, `split`).
- `ui-native-compare` runs `openingscreen` at 1920x1080, ticking until
  both players call `Finish`, with the game's answers on both sides
  (`getFontBitmapSuffix` -> `_s`, `getLocByStr` -> its key, as
  `ffx-iggydump`'s): no input, because pc-ui.md lists no calls into this
  movie.

Result: `openingscreen.swf until Finish: 265 steps compared, 109
differences, 0 native errors`; earlier runs still 0. Ticks 1-154 and the
`Finish` call match; every difference is at ticks 155-262, inside the
`autosave` text that frame 156 lays out with `BitmapTextField`:

    tick 155: calls native ["getLocByStr(Loc_Texture_Saveload_Attention_Before_Game)",
      "getFontBitmapSuffix()", "getFontBitmapSuffix()", ... one per glyph]
      / Ruffle ["getLocByStr(...)", "getFontBitmapSuffix()", "getFontBitmapSuffix()"]

The text is the `getLocByStr` key itself (the harness echoes it), so its
glyphs (`76_s` for `L` ...) mostly do not exist in the movie. Flash throws
ReferenceError #1065 from `getDefinitionByName` on a missing name; the
native runtime answers `null` because Ruffle evidently does for the first
lookup (only the `as Class == null` branch calls `getFontBitmapSuffix`
again, and Ruffle makes that second call). Ruffle then stops after one
glyph, the native runtime goes on per glyph: one guess is that Ruffle
throws on the retry and abandons the frame script. Not yet explained with
evidence; the next step is Ruffle's AVM log for frame 156, or a real
`getLocByStr` answer (the English string from the game's table) so the
glyphs exist and the missing-name path is not taken. `ENTER_FRAME`
listeners, `Timer` and `Tween`'s own timing are not modelled yet; the
title screen never reached them before `Finish` in this run.

Iggy-vs-Flash questions added:

1. `getDefinitionByName` on a missing class: Iggy null or an error?
   `BitmapTextField`'s retry (`as Class == null`, ask the suffix again)
   reads as written for null.
2. What `getLocByStr` returns at boot for this key (the replay logs have
   it): the comparison should use it.

### Milestone 3, third step: the game's `getLocByStr` answer

- `getLocByStr`, as FFX.exe answers it: `InitIggyHelper` (0x006e96c0) puts
  one key in the map, `Loc_Texture_Saveload_Attention_Before_Game` ->
  0x1f9; `IggyCallback_lookupName_006e9590` finds it and
  `GuideMap_setLocationText_006e9870` returns `SaveDataGetLoc(0x1f9)` (line
  0x1f9 of `FFX_LOC_KIT_PS3_US.BIN`, CR dropped) with `@el@` turned into
  newlines (`LocText_ConvertLineBreaks_006e9700`). `ui-native-compare`
  now reads that line from the player's archive at run time and gives it to
  both sides; any other key is `undefined`. The text itself is not in git.
- `getDefinitionByName` on a missing class: Ruffle throws ReferenceError
  #1065 (`get_defined_value_handling_vector`, as Flash), and the native
  runtime does the same again. Iggy: not established. `iggy_w32.dll` has
  `getDefinitionByName`, `ReferenceError` and "Uncaught exception %v %s%0I
  in method %*S" among its strings, but nothing that shows which it does;
  this needs a disassembly of its native. With the real text the glyphs
  exist, so the boot path no longer depends on it.
- Code-added children (`addChild`) go after the timeline's in the render
  list and report depth 0, as Ruffle's probes show (`@0` for every glyph).

Result: `openingscreen.swf until Finish: 265 steps compared, 9505
differences, 0 native errors` (earlier runs 0). The layout now runs
through the real glyphs, so every tick from 155 on differs in the
caption's glyph nodes. The first cause found: `BitmapTextField`'s `_scale`
(a `Number` slot) is read (`scaleX = _scale * fontSize`) but no
`setproperty`/`initproperty` names it in the generated code. Natively it
stays NaN and the glyphs keep scale 1; in Ruffle they get 0.555. So it is
written another way (a slot id, a setter path, or a namespace) that the
translator or runtime resolves differently. That is the next thing to
trace, then `textFrame`'s width (native 1920, Ruffle 500 from the
`width` setter path). `ENTER_FRAME` listeners, `Timer` and `Tween` timing
are still not built: the caption's scroll needs them after these.

### Milestone 3, fourth step: `openingscreen` at 0 differences

Four causes, each found by reading the generated code and Ruffle's source,
fixed in that order (differences after each: 9505, 9397, 8856, 216, 0):

1. Slot default values. `BitmapTextField`'s `_scale` is never written by
   any op: its trait carries the value (`vkind` Double,
   `0x3f92f1a9fbe76c8b`, about 0.0185; times `fontSize` 30 = 0.555). AS3
   compilers put a constant initializer there, not in the constructor. The
   translator dropped `TraitKind::Slot`'s `value`. `ClassDef::slots` and
   the activation layout are now `(name, type, Lit)` (`ffx_ui_rt::Slot`),
   `Lit::Type` meaning "the type's default"; `slot_init` coerces an `int`
   constant into a `Number` or `uint` slot. Class (static) and script
   slot defaults are not read yet (all 17 runs match without them; check
   them before milestone 4).
2. Frame script order. A child placed on its parent's new frame queued its
   frame 1 before the parent's frame was queued, so `SpecialTextLeft_2`'s
   `frame1` (`width = 500`) ran before the root's `frame156`
   (`width = 1920`) and lost. Ruffle's `run_frame_scripts` runs a clip's
   own script, then its render list (children by depth); `run_pending`
   now runs each batch in that tree order (clips outside the tree after,
   in queue order).
3. Twips from AS3 `x`/`y`: Ruffle's `Twips::from_pixels` truncates toward
   zero (NaN 0); the runtime rounded (13145 vs 13144 for one glyph).
4. Matrix bits. `scaleY` now builds `c`/`d` from `rotation + skew` as
   Ruffle's `set_scale_y` does: on an unrotated clip that is
   `-sin(0 + -0.0) * s` = -0.0 where `atan2(-c, d)` gave +0.0 (the
   comparison checks the `f32` bits). A NaN scale builds 0. Transformed
   bounds round ties to even (Ruffle's `round_to_i32`), not half away
   from zero: a 0.555-scaled glyph is 388 twips wide, not 389.

Result: `openingscreen.swf until Finish: 265 steps compared, 0
differences, 0 native errors`, `TOTAL: 0 differences` over all 17 runs.
`ENTER_FRAME` listeners, `Timer` and `Tween` timing are still not built;
nothing before `Finish` in this run depends on them.

Iggy-vs-Flash questions added:

1. Twip conversion of `x`/`y` (truncate, as Ruffle and Flash) and of
   transformed bounds (ties to even): what Iggy does is not established;
   these follow Ruffle.
2. Frame script order for a child placed on its parent's new frame
   (parent first): Ruffle's and Flash Player 10+'s order, not checked
   against Iggy.
3. The sign of a zero matrix entry: Iggy draws the same either way; it
   matters only to the bit-exact comparison.

Next: milestone 4, the shared framework and `pausemenu`.

## Milestone 4: the shared framework and `pausemenu` (in progress, 2026-12-09)

Work list (`abc-survey`, before this step): `pausemenu.swf` 8 kinds
(CallSuperVoid 13, LookupSwitch 5, Call 4, HasNext2 4, NextName 4,
CallSuper 3, DeleteProperty 2, GetGlobalScope 2). Preview:
`saveload_jp.swf` 14 kinds (the same plus BitOr, LShift, RShift, PushInt,
NewCatch and one exception handler), `escmenu.swf` 12 (the same as
`saveload_*` without the exception handler; LookupSwitch 49,
CallSuperVoid 39).

Added:

- Translator: `lookupswitch` (offsets from the instruction's own start, as
  AVM2; a `match` on ToInt32 with the default arm), `call`, `callsuper` /
  `callsupervoid` (`rt.call_super`: the first definition above the
  method's class, else the builtin base's native member),
  `deleteproperty`, `getglobalscope`, `hasnext2` / `nextname` /
  `nextvalue`. Interface methods (no body) become stubs that raise a
  TypeError if ever called. Class (static) and script-level `var`s carry
  their trait defaults (`ClassDef::static_slots`,
  `MovieDef::script_slots`); stores to them coerce to the declared type.
  A class's methods start with the class objects of their chain in scope
  (`rt.class_scope`: the scope `newclass` captures), so statics such as
  `Panel.STATE_INVALID` resolve by name from instance code.
- Runtime: for-in walks array indices, then dynamic properties in
  insertion order. Ruffle's order is its hash table's bucket order
  (`DynamicMap::next`), Iggy's unknown: not settled yet. A symbol's class
  runs its defining script before its first instance (`ensure_class`).
- `pausemenu.swf` is translated (598 methods, 9,942 ops, 17,207 lines of
  method code, 1.73 lines/op, 689 KB of source; translating all 15 movies
  1.4 s) and in `NATIVE`.
- `ui-native-compare` plays `pausemenu` as `Pause_ShowScreen` /
  `Pause_HideScreen` drive it (`showPause("pause")`, 60 ticks,
  `hidePause()`, 30 ticks, then a second, shorter pause). The tick counts
  are a plausible pause, not a recorded one: no replay shows the pause
  yet, and the game's per-frame off-screen mouse move is not sent. A
  native call that fails is now a recorded difference, not an abort.

Result: the 17 earlier runs stay at 0 differences;
`pausemenu.swf show/hide: 147 steps compared, 151 differences, 143 native
errors` (TOTAL 294). The root failed to build on every tick with
`ReferenceError #1065: Variable STATE_INVALID is not defined` in
`commen_script.Panel`'s constructor, so `showPause` was never registered.

Root cause (fixed): `Panel`'s script initializer never ran, so its class
object did not exist when the first `Panel` subclass was constructed and
`rt.class_scope` left it out. A script runs lazily when `find_prop` falls
through every scope object without finding the name. Inside a script
initializer the global object is always on the scope stack, and
`has_prop(global, name)` answers true for every script trait (traits exist
on the global from load). So `getlex Panel` in `Container`'s initializer
(the base classes pushed before `newclass`) stopped at the global, read an
unset dynamic property (undefined: the base passed to `newclass` is not
used) and never ran `Panel`'s script. Instance methods saw it fail later,
because their scope (`class_scope`) has no global. AVM2 initializes a
script on the first lookup of one of its traits from outside it; the fix
skips the global in `find_prop`'s scope walk so the fall-through path, the
one that runs the defining script, is taken for global names. A script's
own traits do not re-run it: `scripts_run` is set before its initializer
starts.

After the fix: the 17 earlier runs stay at 0; `pausemenu` still has 151
differences and 143 native errors, now all `ReferenceError #1069:
Property ADDED_TO_STAGE not found.` (the next line of `Panel`'s
constructor: `addEventListener(Event.ADDED_TO_STAGE, onLoaded)`). The
runtime has no event dispatcher at all yet: `Event` knows only
`ENTER_FRAME` and `COMPLETE`, and nothing implements `addEventListener` /
`dispatchEvent`. The framework is event-driven (`Panel` goes from
`STATE_CTOR` to `STATE_LOAD` only through `addedToStage`), so the next
step is an `EventDispatcher` on every display object and on movie classes
that extend it: listener lists per type with priority and capture flag,
`addedToStage` dispatched when a child joins the stage tree (in Flash's
order: the parent before its children), `ENTER_FRAME` broadcast on the
tick in Ruffle's order, then `Timer`/`setTimeout`/`Tween` on the tick
clock, `MouseEvent`/`KeyboardEvent` constants and `Keyboard`/`Mouse`.
Constants `pausemenu` reads (`get_prop` on a class): `ENTER_FRAME` (10),
`MOUSE_MOVE`, `KEY_DOWN`, `TIMER`, `ROLL_OVER`/`ROLL_OUT`, `MOUSE_WHEEL`,
`MOUSE_OVER`/`MOUSE_OUT`/`MOUSE_DOWN`, `CLICK`, `IO_ERROR`, `COMPLETE`,
the `Keyboard` keys and the framework's own `DPAD_*`/`BUTTON_*`.

Also not built yet: `ENTER_FRAME` listeners,
`Timer`, `setTimeout`, `Tween` timing on the tick clock, events with
capture/bubble, `Mouse`, interface tests in `is`/`as`.

Iggy-vs-Flash questions added:

1. for-in order over dynamic properties (Ruffle: hash bucket order).
2. `callsuper` to a builtin base method: follows Flash.

### Milestone 4, second step: the event model, `pausemenu` at 0 differences

`ffx-ui-rt/src/events.rs` implements the AS3 event model with Ruffle's
semantics (the comparison target; Ruffle `core/src/avm2/events.rs`,
`globals/flash/events`, `frame_lifecycle.rs`, `timer.rs`):

- `EventDispatcher` on every display object, on movie classes that extend
  it (`fl.transitions.Tween`) and on `new EventDispatcher()`/`Timer`/the
  stage, kept in side tables (listeners and event fields by object), so a
  movie class extending `Event` (`TweenEvent`) gets its builtin part from
  `super(..)`. `addEventListener` (capture flag, priority; a function is
  added once per capture flag, whatever its priority), `removeEventListener`,
  `hasEventListener`, `willTrigger`, `dispatchEvent` (a dispatched event is
  `clone()`d first, as `EventDispatcher.as`). A method read twice is the same
  listener (AVM2 caches a method closure per object); two `newfunction`
  closures are not.
- Dispatch: ancestors fixed first (the stage above the root), capture from
  the top, at target, then bubbling; listeners per object by priority, then
  registration order, list fixed before the first runs; `stopPropagation`
  lets the current object finish, `stopImmediatePropagation` does not;
  listeners run with `this` the global object; an error is logged and the
  dispatch goes on.
- Broadcast list (`enterFrame`, `frameConstructed`, `exitFrame`, `render`):
  every display object that registered one, on or off the stage, in first
  registration order, at-target only, one event object; entries added
  during a broadcast wait for the next. Tick: advance, `enterFrame`,
  `frameConstructed`, frame scripts, `exitFrame`, then timers (Ruffle runs
  `update_timers` after the frame; ids from 1, at least 10 ms).
- `added` (bubbles) then `addedToStage` on a timeline object after its
  constructor (Ruffle's `fire_added_events`; the root is on the stage while
  its children are built); `addChild` fires `removed` from an old parent,
  `added`, and `addedToStage` on the subtree when it joins the stage;
  `removeChildAt` and timeline removals fire `removed` and, on the stage,
  `removedFromStage` on the subtree.
- Constants: `Event`, `MouseEvent`, `KeyboardEvent`, `TimerEvent`,
  `IOErrorEvent`, `EventPhase`, `Keyboard`; `Mouse.hide/show` no-ops;
  `setTimeout`/`setInterval`/`clear*`; `new MovieClip()`/`new Sprite()`
  (Tween's `_mc`), `Rectangle`/`Point` as plain value objects; `stage`,
  `root`, `stage.focus`, the root's `parent` is the stage.

Root causes of the remaining `pausemenu` differences, in order:

1. `ReferenceError #1069 ADDED_TO_STAGE` in `Panel`'s constructor: no event
   model (above). After it: 122 differences, 1 error.
2. `ReferenceError #1065 Variable Rectangle is not defined` in
   `Environment` (`resolution`, `safeArea`): no `flash.geom`. After it: 122
   differences, 0 errors, all one cause:
3. After `showPause` the native `root/@1` ran one frame ahead of Ruffle (tick
   3: frame 2 / 1). `showPause` calls `gotoAndPlay` from a callback; the
   runtime held the playhead for the next tick only for gotos made in frame
   scripts. Ruffle's `run_inner_goto_frame` sets `skip_next_enter_frame` for
   every explicit AS3 goto in a SWF of version 9 or lower, wherever it is
   called from. The runtime now does that for every goto from code.

Result: `pausemenu.swf show/hide: 147 steps compared, 0 differences, 0
native errors`, `TOTAL: 0 differences` (all 18 runs).

Known gaps (no current movie shows them): construction of timeline
children happens during the advance, before `enterFrame` (Ruffle builds
them after it, in `construct_frame`), so a child's constructor that adds an
`enterFrame` listener to an existing broadcast object would see this tick's
`enterFrame`; gotos do not run Ruffle's nested `frameConstructed`/`exitFrame`
(only SWF 10+ does); no mouse or keyboard input is sent yet; the broadcast
list keeps objects forever (Ruffle's are weak).

Iggy questions added:

3. Does Iggy skip the next advance after a goto from a callback (Ruffle:
   yes for SWF <= 9)?
4. Broadcast order of `enterFrame` (Ruffle: first registration order, off-stage
   objects included).

## Milestone 1b: the native draw path, design (2026-12-09)

### How a movie reaches the screen today (read from the code)

**Original.** `FFX.exe` calls the 41 Iggy imports in `iggy_w32.dll`. At
startup `IggyGDraw_setup_00a3baf0` makes the GDraw context
(`gdraw_createContext_00a35780`, which fills the 35-slot function table at
`0x01a85828`) and hands it to `IggySetGDraw`. `IggyPlayerDraw` (in the DLL)
walks the display list, tessellates (the stages `ffx-iggy-draw` ports) and
calls table slots (`MakeVertexBufferBegin/End`, `RenderingBegin`,
`RenderTileBegin`, `DrawIndexedTriangles`, ...) on the game's D3D11 device.

**Rust port, Ruffle path** (`crates/ffx-host/src/iggy.rs`, feature `swf`).
The DLL is gone: each import is a host function. `IggySetGDraw` records
nothing the draw uses. `IggyPlayerCreateFromMemory` starts an
`ffx_swf::stage::Stage` (Ruffle, one thread per player);
`CallFunctionRS`, `TickRS`, `SetDisplaySize`, `DispatchEventRS` go to it.
`IggyPlayerDraw` (`iggy::draw`) takes the stage's premultiplied RGBA image
(`swf::draw`) and `Gfx::composite`s it over `GDraw`'s target view at the
origin `IggyPlayer_tickDraw_00a3d9f0` set (`GDRAW_STATE +0x780/+0x6c8`).
So today **the ported GDraw device is never called for a movie**: the image
is a bitmap blended by the host's own D3D11 layer. Without the `swf`
feature the players are null.

**Native today.** `ffx-ui-native` (generated from the movies) +
`ffx-ui-rt::Rt` run the AS3 and the timeline (`tick`, `call`, `take_calls`,
`snapshot() -> Vec<Node>`: path, id, depth, matrix, colour transform, clip
depth, visibility, blend, ratio, filters, text). Nothing draws it:
`ui-native-compare` (ffx-swf example) only compares `Node` lists with
Ruffle's. `MovieDef.statics` holds shape **bounds only**; shape and glyph
geometry are not in the generated tables, and there is no `UiPlayer` trait
or `FFX_UI_NATIVE` reader in the code yet (the switch above is design).

### The native path

```text
IggyPlayer* import (ffx-host)            host thread / render thread
   -> UiPlayer (trait)  --- Ruffle impl (ffx-swf Stage, image -> composite)
                        --- Native impl:
        Rt (ffx-ui-rt)           call/tick/dispatch  -> display list
        DisplayList::flatten()   Nodes -> ordered DrawItems (matrix, cxform,
                                 clip depth -> mask levels, blend, fills)
        ffx-iggy-draw            shape records + matrix -> FillMesh /
                                 stroke band -> vertex + index bytes
        GdrawSink (trait, 35 slots, the ffx-iggydump table)
           --- GuestSink : Exec::call_stdcall(table[slot], words) on the
                           render thread (the ported GDraw runs: pixels match)
           --- RecordSink: the same jsonl as ffx-iggydump (parity, tests)
```

Pieces, in build order (each ends in a check):

1. **Geometry in the tables.** The translator emits, per shape id, its
   records (`ShapeRecord`, as `MorphDef` has them), fill and line styles
   (`FillDef`/`LineDef` exist), and per bitmap the pixel source. `statics`
   keeps the bounds. Additive to `ffx-ui-abc` (`tables.statics` at
   `lib.rs` ~l.637); it is not in the box translation yet. Check: record
   counts equal `ffx-swf`'s parse of `box.swf`.
2. **`Rt::snapshot` carries what the draw needs**: it already has matrix,
   `ColorTransform`, `clip_depth`, `visible`, `blend`, `ratio`; keep it the
   single source (no second walk). Add a `draw_list()` that returns Nodes in
   depth-first draw order with the character id (shape/morph/text/bitmap).
3. **`ffx-ui-draw` (new crate, additive)**: `DisplayList -> Vec<GdrawCall>`.
   Per item: matrix twips->pixels, `Matrix{a,b,c,d,tx,ty}` of
   `ffx-iggy-draw`, `shape::tessellate` per fill (`Params::new(matrix, sx,
   sy)`), `shape::buffer` for the bytes, then the state words of
   "Draw stream" (id, flags, kind, blend, stencil masks, colour times
   cxform, scissor, texgen). Vertex buffers are cached per (shape, matrix
   scale) as Iggy does (made in frame 1, reused: 45 `MakeVertexBuffer*` once,
   then 48 draws a frame for box). Masks: stencil-only draw (flags 0,
   write 2) then content with test 2 (box). Text/glyph layout is the part not
   in `ffx-iggy-draw` yet: box tips need it (`textbox`), so the first slice
   must either carry glyph shapes from `DefineFont3` through the same shape
   path or stay on Ruffle for text-bearing movies (the icons and `speed_*`
   have no text and are one bitmap draw each: the cheapest native movies).
4. **`GdrawSink` + `GuestSink`.** One trait method per slot (names and `ret n`
   counts already in `ffx-iggydump/src/dump.rs`; do not edit that crate, copy
   the signatures). `GuestSink` needs guest memory for the 0x80-byte render
   state, the matrix and colour blocks the state points at (`+0x18 +0x28
   +0x2c`), and vertex/index buffers (`IggyGDrawMallocAnnotated` is
   already a host function): build them with `Exec`'s heap, then
   `call_stdcall(read(0x01a85828 + 4*slot), &words)`. Calls must run on the
   render thread inside the game's `IggyPlayerDraw` (the target view and
   origin are set just before it), `RenderingBegin/End` bracketing exactly
   as the log of the original shows (two nested pairs, one tile).
5. **`UiPlayer` + switch**, in `ffx-host::iggy`: `trait UiPlayer { call,
   tick, ready_to_tick, dispatch_mouse, set_display_size, draw }`. Ruffle's
   `draw` returns the image to composite; native's `draw` emits the sink
   calls and returns nothing to composite. Creation reads
   `FFX_UI_NATIVE` once (`box,chocobo` names match the archive's file stem;
   `all` = every movie present in `ffx_ui_native::MOVIES`; `none` or unset
   = Ruffle; a name not in `MOVIES` falls back to Ruffle and logs once).
   Ruffle stays the default until a movie passes its gate.

### Parity: the original's GDraw call stream

The target is what the DLL sends GDraw per frame, so compare calls, not
pixels, first:

- **Reference** (exists): `ffx-iggydump` (i686, loads the game's
  `iggy_w32.dll`, 35 recording stubs) writes `frameNNN.jsonl` per movie: one
  object per call, with the render state's first 0x80 bytes and the vertices
  each draw reads, `vbN.vtx/.idx`, texture bytes. This is the original's
  stream, produced offline with no game window. It needs a driver script per
  movie that matches the real sequence (box: `OnPlay(0, text)`,
  `GotoFrameRS`; the same steps `ui-native-compare` already has).
- **Candidate**: `RecordSink` writes the same jsonl from the native path
  (same JSON field order, handles renumbered by creation order, floats as
  hex bits), driven by the same step list.
- **Compare**: a small Rust binary in the new crate (not in `ffx-iggydump`):
  per frame, calls in order, then per call the arguments after normalization;
  vertex/index bytes compared byte for byte (the `ffx-iggy-draw` rule); render
  state words compared field by field with the table above; first difference
  printed with call index. Gate: 0 differences over 60 frames for box,
  box_kr, box_ch; then the same for the other movies.
- **Spread rule**: two `ffx-iggydump` runs of one movie must agree first
  (draw id and dynamic pointers may vary): the allowed spread is what these two
  differ in; native must stay inside it (the plan's rule).
- **In game**: the hook's capture (`docs/drawdiff.md`, `scene-gate.sh`
  `iggy-hud` replay) of an original run against an `ffx-rust` run with
  `FFX_UI_NATIVE=box`: with Ruffle those items are in `rust.txt` as "by
  design"; with native they should leave `rust.txt` (GDraw's draws are then the
  same D3D11 stream), which is the end-to-end proof.

### Why the box slice was not built in this pass

It is not a small step: geometry is not in the tables (1), `Rt` has no draw
list (2), the draw-state builder and sinks (3, 4) are new, the tip's text
needs glyph shapes (3), and the host does not depend on `ffx-ui-native` yet
(5). The smallest worthwhile first slice is a `RecordSink` + compare of a
code-less icon (`speed_2`: one bitmap draw), then `box`; the host hookup
comes after the compare passes at 0 differences.

### Milestone 1b, first slice: `speed_2` drawn natively into a recording sink (2026-12-09)

`crates/ffx-ui-draw`: `Native` (Rt from `ffx-ui-native`, shapes and bitmap
sizes read from the SWF at runtime with the `swf` crate, so no change to
`ffx-ui-abc`'s tables), `GdrawSink` (the calls this slice makes; the other
slots follow with the movies that need them), `RecordSink` (canonical text
per call), `orig` (reads `ffx-iggydump`'s jsonl into the same text) and
`ui-draw-compare`. `swfshape.rs` is a copy of `ffx-iggydump`'s (a binary
crate: move it into a library when that agent is done).

```text
IGGYDUMP_MOVIES=speed_2 ffx-iggydump <dir> 60        # i686, the original's stream
FFX_GAME_DIR=... ui-draw-compare <dir> speed_2 60
compare speed_2: 60 frames, 545 calls, 0 differences
```

Compared per call, in order: `SetAntialiasTexture`, `GetInfo`,
`SetViewSizeAndWorldScale`, `RenderingBegin/End`, `RenderTileBegin/End`,
`MakeVertexBufferBegin/End` (format, sizes, FNV of the vertex and index
bytes against `vbN.vtx/.idx`), `MakeTextureBegin/End` (size, format, flags),
`DrawIndexedTriangles` (counts, the 32 render-state words with pointer words
as null/not null, the inverse 2x2 and the matrix as `f32` bits, texture
handle). A one-field change in a copy of one frame's record makes it report
1 difference. Not compared yet: texture texels (the 64x64 RGBA upload, no
upload function in the slice), the draw's primitive words (pointers). Not
drawn yet (the slice errors out): masks, blends, filters, gradient and
solid fills, text. For `box`: those four plus the 45 vertex buffers and
glyph shapes.

### Input paths (2026-12-09)

`ffx-ui-rt/src/input.rs`: `Rt::key_event`, `mouse_move`, `mouse_button`,
`mouse_wheel` deliver `KeyboardEvent`/`MouseEvent` to the stage, as Ruffle
does with no focus and nothing under the pointer (there is no hit testing
yet, so a pointer over a movie's own clips would differ). `Stage::key`
(ffx-swf) feeds Ruffle the same keys. `ui-native-compare` plays
`openingscreen input` (move off screen, keys, move over the screen, click,
wheel, Finish) and `pausemenu input` (the game's off-screen move, navigation
keys, confirm/cancel, click, wheel, around `showPause`/`hidePause`):
`277` and `165` steps compared, 0 differences. Neither movie is known to
react to these inputs (`openingscreen` has no input code; `pausemenu`'s
`commen_script.Input` listens on the stage once `addListener` is called),
so the zero shows the paths agree, not that a menu reacts: `saveload_*` and
`escmenu` will exercise them. Unit test `input::tests` checks the stage
listeners receive `keyCode`/`shiftKey`.

## Iggy runtime semantics (read from `iggy_w32.dll`, 2026-12-10)

Addresses are in `iggy_w32.dll` (image base 0x10000000). Tests that pin
them: `crates/ffx-ui-rt/src/iggy_tests.rs`. The AS3 class library is built
by `FUN_1001c030` (registers every class, getter, setter and method with
its name); the handlers below are the ones it points at.

| Question | Iggy | Runtime | Status |
|---|---|---|---|
| `x`/`y` twips | `DisplayObject.x` getter 0x1006b8c0 returns `(double)*(float*)(obj+0x90)`; setter 0x1006b940 stores `(float)v` (NaN to 0), sets dirty bit, no twip rounding. `y`: 0x1006b8f0 / 0x1006b9d0 (+0x94). Rectangle, Vector3D `x`/`y` are plain f32 too (0x1006ab30) | `lib.rs` `set_prop` "x" / "y": truncates to twips, matrix `tx` is `i32` twips | differs; proposed (a pixel-valued translation next to the twip matrix); test `x_y_are_f32_pixels_not_twips` is `#[ignore]` |
| Frame-script order, parent vs child | `FUN_1000efa0` (called by `iggy_play_framescripts` 0x1000f3e0): runs the node's own script (`FUN_1000eda0`, the script of frame `+0x108 - 1`), then recurses over children in child-list order (`+0xc`, next `+8`; 4-slot nodes by slot), stops at the first script that sets the abort flag `+0x21f5` | `run_pending` runs a clip's script, then its render list by depth | agree (parent first, then children) |
| `for in` / `for each` order | not found: AVM2 `hasnext2` / `nextname` handlers were not located in the budget (no strings to anchor them) | insertion order | open |
| `getDefinitionByName` | 0x10086b20: argument not a string throws id 0x78; a name with no `.` or `::` that is not defined returns null (0x10086c30 then return of `&DAT_100c8091`); a `pkg.Name` or `pkg::Name` that is not found throws id 0x76 | was ReferenceError #1065 for every miss | fixed for the plain name (null); qualified miss still throws (Flash's #1065 instead of Iggy's id 0x76); test `get_definition_by_name_missing` |
| `enterFrame` order | not a display-list walk. Event names have a phase id (+0x1a); 1 activate (0x10003c80 "Activate event"), 3 enterFrame, 4 render. `addEventListener` 0x10037fd0 appends a phase-3 dispatcher at the TAIL of the list `player[phase + 0x26]`, other phases at the head. `FUN_100392c0(player, 3)` walks that list, then the dispatcher's listeners (`+0x14`, next `+8`). Phase 3 is inferred from the name table order (activate, deactivate, enterFrame, render) and the two confirmed phases | `broadcast` walks `ev.broadcast` in registration order | agree; test `enter_frame_goes_in_registration_order` |
| Tick order | `FUN_10014980`: timeline update (`FUN_1000ee90`, `FUN_100146e0`), then phase 3 `enterFrame`, then queued gotos (`FUN_1000ec60`), `FUN_10013a60`, then frame scripts (`FUN_1000f3e0`), then phase 4 render if flagged. Frame scripts run after `enterFrame` | `tick`: advance, `enterFrame`, `frameConstructed`, `run_pending` | agree on order; Iggy has no `frameConstructed`/`exitFrame` (no string in the DLL), the runtime broadcasts them |
| Visibility before SWF 11 | `visible` getter 0x10065670 reads bit 6 of `obj+0x61`; setter 0x100656a0 flips it unless `obj+1 & 8`. No version test. `_IggyConfigureVersionedBehavior` 0x10003020 sets flags for SWF > 5, 7, 9, 11, 13 (`DAT_100c8510`, `DAT_100d32fc`, `DAT_100c6010`, `DAT_100c6014`, `DAT_100c6018`); their users are the HTML text parser (0x10076be0) and a 0x10092f50 draw flag, not `visible` | one `visible` flag | no versioned visibility rule found; agree |
| `PlaceObject` replace on an empty depth | not found (tag switch at 0x10009900 region, case 0x1a, not read) | not checked | open |
| Caught-error object | `Error` is a class with one slot at `+0x17` holding the constructor's first argument (0x100886f0, args `?Id`). `message`, `name` and `toString` all use the same getter 0x10088790 (so `e.name == e.message == e.toString()`); `errorID` getter 0x10082c90 returns tagged 2 (integer 1); `getStackTrace` 0x10082310 returns null. Engine errors are built by `FUN_1004b970` for ids 0x71..0x79 from pre-interned strings (`player[id + 300]`); the text of those strings was not read | Flash-style `Error #n` strings, `AsError` | differs; proposed (the translator owners decide how much of Error to model); message texts unread |
| `textWidth` | getter 0x10080950 returns `*(float*)(textRecord + 0x8c) + 1.0`; `textHeight` 0x10080910 is `f(textRecord + 0x90) + 2.0`. The record is filled by the layout `FUN_100516d0` (12,954 bytes, not decoded). So Iggy adds 1.0 px to the laid-out width, which explains 1.0 of the 1.76 px gap (270.1 vs 268.34); the other 0.76 px is in the glyph advances of the layout | `text_width` (Flash rule, twip truncation per glyph) | differs; proposed: add 1 px to the box tip's width and read the advance code in 0x100516d0 (TextField is escmenu's file) |

Not done: `for in` order, `PlaceObject` on an empty depth, the error
message strings, the layout advances. Each needs the AVM2 interpreter or
the tag loader read; start from `FUN_10009900`'s tag switch and the opcode
jump table.
