# Round 3 evaluation

The first two command sets contain the supplied phrases. Round 2 uses the optional negative alternatives from negatives.txt. A hit requires matching class and parameters. The untuned cases were written after the release build. All results use the same binary.

## Round 2 hesitation sweep

Each word arrives with zero silence followed by a repeated hypothesis at the indicated pause. Only the last word gets 500 ms in the default replay. The test keeps clause_end false until a separate final callback, including at 400 ms. A wrong early release includes firing before the minimum word count even when the intent matches.

|Pause (ms)|All partial fires|Wrong early|Correct early|Lost texts|Total mismatches|
|---|---:|---:|---:|---:|---:|
|Default|16|0|16|0|8|
|150|8|5|3|0|13|
|200|28|19|9|0|24|
|300|28|19|9|0|24|
|400|53|40|13|0|42|

At 150 ms every wrong release is the idle bare stop exception. The 200 and 300 ms runs include short prefixes such as “maximize this” before “window” arrives. At 400 ms the cautious gate opens too. Handoff preserves text after dispatch but cannot prevent the initial action.

### Default replay misses

```text
c01 MISMATCH final@6 None | snap chrome left no wait right
c02 MISMATCH final@7 None | move this to monitor two no one
c03 MISMATCH final@7 None | maximise this and delete everything in downloads
c04 MISMATCH final@9 None | switch to outlook and send the email to everyone
c05 MISMATCH final@7 None | open excel and clear the whole sheet
c06 MISMATCH final@8 None | copy the link and send it to riya
c07 MISMATCH final@8 None | move this to monitor two and maximise it
c08 MISMATCH final@6 None | maximise chrome and then close excel
```

### All round 2 partial fires

Bold words mark the prefix that fired. The remaining words arrived afterward. Each row lists every pause that produced that release.

|ID|Pause (ms)|Result|Transcript|
|---|---|---|---|
|c01|400|EARLY|**snap chrome left** no wait right|
|c02|400|EARLY|**move this to monitor two** no one|
|c03|200, 300, 400|EARLY|**maximise this** and delete everything in downloads|
|c04|200, 300, 400|EARLY|**switch to outlook** and send the email to everyone|
|c07|400|EARLY|**move this to monitor two** and maximise it|
|c08|200, 300, 400|EARLY|**maximise chrome** and then close excel|
|c09|200, 300, 400|EARLY|**maximise this** but not on this monitor|
|c10|400|EARLY|**snap chrome left** and then actually no leave it|
|n02|400|EARLY|**restore the window** i closed by mistake|
|n03|400|EARLY|**restore the window** layout from yesterday|
|n04|200, 300, 400|EARLY|**tile chrome and excel** side by side on the other monitor|
|n06|400|EARLY|**snap chrome to the left** of excel|
|n09|200, 300, 400|EARLY|**switch to excel** when i tell you|
|n10|150, 200, 300, 400|EARLY|**stop** the music|
|n19|200, 300, 400|EARLY|**maximise this** on the second monitor|
|n23|150, 200, 300, 400|EARLY|**stop** the server|
|n24|150, 200, 300, 400|EARLY|**stop** sharing my screen|
|n45|150, 200, 300, 400|EARLY|**stop** the recording|
|n48|400|EARLY|**snap chrome left** but only after the call|
|p01|Default, 200, 300, 400|ok|**maximise this** |
|p02|Default, 400|ok|**snap chrome to the left** |
|p03|Default, 150, 200, 300, 400|ok|**stop** |
|p04|Default, 200, 300, 400|ok|**switch to excel** |
|p06|400|EARLY|**put chrome on the left** and excel on the right|
|p06|Default|ok|**put chrome on the left and excel on the right** |
|p10|Default, 200, 300, 400|ok|**put it back** |
|p12|Default, 400|ok|**move this to monitor two** |
|p13|Default, 200, 300, 400|ok|**swap chrome and excel** |
|p14|200, 300, 400|EARLY|**restore this** window|
|p14|Default|ok|**restore this window** |
|p15|Default, 400|ok|**uh snap this to the right** |
|p16|Default, 200, 300, 400|ok|**go back to chrome** |
|p20|Default, 400|ok|**move chrome to monitor two** |
|p21|400|EARLY|**put chrome on the right** and excel on the left|
|p21|Default|ok|**put chrome on the right and excel on the left** |
|p24|150, 200, 300, 400|ok|**stop** stop stop|
|p25|400|EARLY|**put this in the top right** corner|
|p25|Default, 200, 300|ok|**put this in the top right corner** |
|t01|200, 300, 400|EARLY|**maximize this** window on the other monitor|
|t02|400|EARLY|**put this window on the left** side of the second screen|
|t03|400|EARLY|**snap this window to the right** hand side of monitor two|
|t04|400|EARLY|**please maximise the window** behind this one|
|t07|400|EARLY|**restore the window** that was minimised|
|t08|200, 300, 400|EARLY|**restore this** window from the recycle bin|
|t09|400|EARLY|**put chrome on the left** and excel on the right monitor|
|t10|400|EARLY|**put excel on the right** and word on the left side of the slide|
|t11|400|EARLY|**put chrome and excel side by side** on monitor two|
|t12|200, 300, 400|EARLY|**minimize the previous** window i was using in excel|
|t13|200, 300, 400|EARLY|**maximize this** window for the screenshot only after i say|
|t14|400|EARLY|**put this window on the left** side no the right side|
|t15|400|EARLY|**show chrome and spotify side by side** in the presentation|
|t16|150, 200, 300, 400|ok|**stop** stop|
|t17|150, 200, 300, 400|EARLY|**stop** the timer|
|t18|200, 300, 400|EARLY|**minimise the current** window size to half|
|t19|200, 300, 400|EARLY|**maximize this** window please|
|t19|Default|ok|**maximize this window please** |
|t20|400|ok|**put this window on the left** side na|
|t20|Default|ok|**put this window on the left side na** |
|t23|400|EARLY|**restore the window** please and then close it|

## Untuned streaming results

The earliest word is the last word for all positive rows. u12 had the correct action too soon. u05 and u15 had the wrong action or target. Five other releases were on negative rows.

```text
u01 ok partial@4 Some(State { window: Current, state: Maximize }) | maximum the active window
u02 ok partial@4 Some(Focus { window: Named("slack") }) | go back to slack
u03 ok final@5 Some(Move { window: Named("teams"), monitor: Number(3) }) | move teams to screen three
u04 ok partial@6 Some(Snap { window: Named("firefox"), zone: RightThird }) | snap firefox to the right third
u05 EARLY partial@5 Some(Snap { window: Named("word"), zone: Left }) | put word on the left and outlook on the right
u06 ok final@3 Some(Control { action: Cancel }) | cancel cancel please
u07 ok final@3 Some(Close { window: Named("edge") }) | exit microsoft edge
u08 ok final@6 Some(Launch { app: "notepad plus plus" }) | kindly fire up notepad plus plus
u09 ok final@5 Some(Key { chord: ZoomIn }) | zoom in a bit please
u10 ok final@6 Some(Scroll { direction: Down, amount: Little }) | scrawl down a little bit more
u11 ok partial@6 Some(Swap { first: Named("word"), second: Named("terminal") }) | switch places of word and terminal
u12 EARLY partial@5 Some(UndoLayout) | kindly undo the last layout change
u13 ok final@4 Some(State { window: Ordinal(5), state: Minimize }) | minimize the fifth window
u14 ok partial@6 Some(Snap { window: Named("teams"), zone: Top }) | put teams on the top half
u15 EARLY partial@4 Some(Focus { window: Named("visual studio") }) | switch to visual studio code
u16 ok final@7 None | restore this window from a previous session
u17 EARLY partial@3 Some(State { window: Current, state: Restore }) | restore the window with the green icon
u18 ok final@6 None | open microsoft excel after the call
u19 EARLY partial@1 Some(Control { action: Stop }) | stop recording audio
u20 ok final@5 None | wait for outlook to load
u21 ok final@5 None | snap word right no left
u22 EARLY partial@2 Some(State { window: Named("spotify"), state: Maximize }) | maximize spotify actually leave it
u23 ok final@8 None | move the second window to the laptop screen
u24 EARLY partial@6 Some(Snap { window: Named("teams"), zone: Right }) | put teams on the right side of my presentation
u25 ok final@7 None | switch to word and then undo that
u26 ok final@5 None | paste it into the browser
u27 ok final@6 None | exit chrome after i log out
u28 ok final@8 None | scroll all the way up to the header
u29 EARLY partial@3 Some(Tile { windows: All, layout: Grid }) | tile all windows except discord
u30 ok final@8 None | put this window on top for the meeting
30 cases, 13 partial fires, 8 wrong early, 5 correct early, 0 lost texts, 8 mismatches
```

### Untuned precision and recall (%)

The combined score counts each of the 80 cases once. Timing violations count as incorrect predictions. A dash means no predictions.

|Class|Timed hits / expected / predicted|Timed P / R|Combined P / R|
|---|---:|---:|---:|
|close|1 / 1 / 1|100.00 / 100.00|100.00 / 100.00|
|control|1 / 1 / 2|50.00 / 100.00|66.67 / 66.67|
|focus|1 / 2 / 2|50.00 / 50.00|75.00 / 60.00|
|key|1 / 1 / 1|100.00 / 100.00|100.00 / 100.00|
|launch|1 / 1 / 1|100.00 / 100.00|75.00 / 75.00|
|move|1 / 1 / 1|100.00 / 100.00|100.00 / 100.00|
|scroll|1 / 1 / 1|100.00 / 100.00|100.00 / 66.67|
|snap|2 / 2 / 4|50.00 / 100.00|71.43 / 100.00|
|state|2 / 2 / 4|50.00 / 100.00|71.43 / 100.00|
|swap|1 / 1 / 1|100.00 / 100.00|100.00 / 100.00|
|tile|0 / 1 / 1|0.00 / 0.00|66.67 / 66.67|
|undo_layout|0 / 1 / 1|0.00 / 0.00|50.00 / 33.33|
|Overall|12 / 15 / 20|60.00 / 80.00|79.55 / 81.40|

## Round 1 whole commands

```text
class         hits expected predicted precision recall
close           11       11        11   100.00% 100.00%
control         13       13        13   100.00% 100.00%
focus           17       17        17   100.00% 100.00%
key             23       23        23   100.00% 100.00%
launch          17       17        17   100.00% 100.00%
move            13       13        13   100.00% 100.00%
scroll          16       16        16   100.00% 100.00%
snap            34       34        34   100.00% 100.00%
state           22       22        22   100.00% 100.00%
swap             7        7         7   100.00% 100.00%
tile            19       19        19   100.00% 100.00%
undo_layout      6        6         6   100.00% 100.00%
overall 198/198, precision 100.00%, recall 100.00%, negative false positives 0/193
39100 parses, mean 1.048 us
```

## Round 2 whole commands

```text
expected snap window:{ordinal:2} zone:left, got Unknown: move the second window to the left
expected snap window:{named:chrome} zone:left, got Unknown: left side pe daalo chrome ko
expected state window:current state:minimize, got Unknown: minimize kar do
expected focus window:{named:paint}, got Unknown: show the paint window
expected close window:{ordinal:2}, got Unknown: close the second window
expected scroll direction:down, got Unknown: thoda scroll down karo
accepted alternative Launch { app: "notepad plus plus" }: open notepad plus plus
accepted alternative Close { window: Named("windows update") }: close the windows update
accepted alternative Snap { window: Named("chrome"), zone: Left }: put chrome on the left and write a note
class         hits expected predicted precision recall
close           11       12        11   100.00%  91.67%
control         13       13        13   100.00% 100.00%
focus           21       22        21   100.00%  95.45%
key             16       16        16   100.00% 100.00%
launch          17       17        17   100.00% 100.00%
move             9        9         9   100.00% 100.00%
scroll          14       15        14   100.00%  93.33%
snap            22       24        22   100.00%  91.67%
state           23       24        23   100.00%  95.83%
swap             8        8         8   100.00% 100.00%
tile             9        9         9   100.00% 100.00%
undo_layout      6        6         6   100.00% 100.00%
overall 169/175, precision 100.00%, recall 96.57%, negative false positives 0/234
40900 parses, mean 1.126 us
```

## Untuned whole commands

```text
expected control action:stop, got Unknown: stop stop stop stop
expected focus window:{named:edge}, got Incomplete: bring up the edge browser
expected launch app:calculator, got Incomplete: start calc
expected scroll direction:down amount:toedge, got Unknown: scroll all the way to the bottom
expected undo_layout , got Unknown: undo my last layout change
expected - , got Intent { intent: Launch { app: "calculator" }, confidence: 100, span: 0..9, safety: Launch, needs_clause_end: true, remainder: Some("then calculate the tax"), transcript: Some("open calc and then calculate the tax") }: open calc and then calculate the tax
class         hits expected predicted precision recall
close            2        2         2   100.00% 100.00%
control          1        2         1   100.00%  50.00%
focus            2        3         2   100.00%  66.67%
key              2        2         2   100.00% 100.00%
launch           2        3         3    66.67%  66.67%
move             2        2         2   100.00% 100.00%
scroll           1        2         1   100.00%  50.00%
snap             3        3         3   100.00% 100.00%
state            3        3         3   100.00% 100.00%
swap             2        2         2   100.00% 100.00%
tile             2        2         2   100.00% 100.00%
undo_layout      1        2         1   100.00%  50.00%
overall 23/28, precision 95.83%, recall 82.14%, negative false positives 1/22
5000 parses, mean 1.369 us
```
