# Tasks list

- write an audio looper in Rust using EGui for the user interface.
- use Jack audio for audio inputs / ouputs and MIDI inputs
- allow to manage 4 tracks
- each track has a start / stop / record buttons
- each track can record either audio from master inputs or from its own inputs (via a 'master' check box)
- each start / stop / record button can be triggered via a MIDI event or via a keyboard shortcut
- we can use a MIDI learn option to get the reference of the triggering event
- to record, the button record must be pushed and then, the recording starts once the play button is pushed
- the record can be triggered if the envelop of the input signal cross a given threshold (via a 'tresh' check box and a 'level' slider)
- a thumbnail of the recorded audio signal is displayed in the track area once the signal is recorded
- the play / stop of all tracks can be triggered via jack transport events
- the application can be used either as a standalone application or a VST3 / CLAP plugin
