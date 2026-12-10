# clHCA

Source: [vgmstream r2168](https://github.com/vgmstream/vgmstream/tree/r2168/src/coding/libs),
clhca.c, clhca.h, clhca_data.h (unchanged). The copyright and ISC-style
permission notice are in COPYING and THIRD_PARTY_NOTICES.md.

SHA-256:

- clhca.c: 4ef480d075acd8da35271aba34a048fc7012fa7a0ca1f014a025080be70043f1
- clhca.h: 083ee638ed41ecb295423cede35c24a2de3659c35b6f6ea5554d7c2ab96af359
- clhca_data.h: bad3edd920331b506e2d141e115c3638d3ab118b4af1752fcec96e9bd64d542c
- COPYING: fcc26d35c4c4365e31f21734f846e4ee362ff0b57ba696085605a7b4768d8763

The project's wrapper is crates/vnab-media-dll/src/hca.c. It keeps the
existing audio ABI and uses the same allocator as the media DLL.
