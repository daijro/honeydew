Honeydew 0.5.6 brings back 0.5.3's steadier Android audio as the new Stable sound mode, makes exports faster, adds fade handles on playlist clips, key detection and better time-stretching, and many fixes from the issue tracker.

- Android sound. A new Sound mode setting with Stable, the default, and Low latency. Stable uses Android's normal audio mode as 0.5.3 did, for lower CPU use and fewer crackles, and screen recorders can capture Honeydew again (#205, #209, #183, #184, #193, #200, #145).
- CPU. Effects on silent channels and idle SoundFont Players rest until sound reaches them again, and analyzers only run while their panel is open, thanks to tw12992 (#189, #183, #184).
- Bluetooth. At small buffer sizes the playhead and meters stay in step with Bluetooth headphones (#145).
- Export. Exports render on their own thread, so they finish faster and show a progress bar with a cancel button. The silent tail ends after 2 seconds instead of 30, and a new Sample rate choice renders a 22,050 Hz project at 44.1 or 48 kHz (#198, #200, #181).
- Time-stretch. Synced audio clips stretch with Signalsmith Stretch on desktop and phones, so loops keep their sound at other tempos (#210, #213).
- Playlist. A selected audio clip has fade-in and fade-out handles on its top edge, Copy in the clip menu closes the menu and says Copied, and copied clips can be pasted into another song (#216, #148, #208).
- Key detection. Detect key in an audio clip's More menu and in the audio clip editor tells you a sample's key and scale (#206, #162).
- Slides. After a slide note, the next note glides on from where the slide ended, in MiniSynth, GMSynth, SuperSaw, DW Sampler and 3x Osc, thanks to tw12992 (#201).
- Play notes that started earlier. A new setting, off by default, plays the notes that began before the playhead when you start in the middle of a song, thanks to tw12992 (#199).
- Rack. Tapping a send's name opens the channel it sends to (#183, #184).
- Browsers. My Files in the sample picker lists every folder of your user folder (#188, #191).
- Sound library. On Android the app asks before downloading the sound library, and Settings can download or remove it (#190).
- Loading. A loading screen shows at start and while a stretched clip renders (#187).
- Lemon plugins. Updated to the latest Lemon Studio, Citrus's Vol > Env no longer silences an operator, and a song with damaged plugin data no longer crashes the app (#194, #215, #180).
