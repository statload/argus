| Build | Engine | Cell | Result | Evidence |
|---|---|---|---|---|
| webpack | chromium | behaviour | passed | click→frame 20.4 / 20.4 ms, navigation median 30.2 / 23.8 ms (off / on), bfcache false/false |
| webpack | firefox | behaviour | passed | click→frame 22 / 21 ms, navigation median 18 / 44 ms (off / on), bfcache false/false |
| webpack | webkit | behaviour | passed | click→frame 20 / 20 ms, navigation median 11 / 15 ms (off / on), bfcache false/false |
| webpack | - | no_duplicates | passed | 3 issue(s), all explained |
| webpack | - | build | passed | browser g8-1794660150-webpack, server g8-1794660150-webpack-node |
| turbopack | chromium | behaviour | passed | click→frame 20.5 / 20.5 ms, navigation median 31.2 / 28.2 ms (off / on), bfcache false/false |
| turbopack | firefox | behaviour | passed | click→frame 20 / 20 ms, navigation median 15 / 25 ms (off / on), bfcache false/false |
| turbopack | webkit | behaviour | passed | click→frame 20 / 20 ms, navigation median 12 / 20 ms (off / on), bfcache false/false |
| turbopack | - | no_duplicates | passed | 2 issue(s), all explained |
| turbopack | - | build | passed | browser g8-1794660150-turbopack, server g8-1794660150-turbopack-node |
