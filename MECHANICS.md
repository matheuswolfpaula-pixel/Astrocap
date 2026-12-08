# AstroCap Linux — Mechanics & Decompiled Reference Sheet (SharpCap 4.1 64-bit)

This sheet records the exact constants, formulas, and rules decompiled directly from the native and .NET binaries inside `/home/wolf/Downloads/SharpCap 4.1 (64 bit).rar` (`SharpCap.StarDetector.dll`, `SharpCap.Cameras.ASI.dll`, `SharpCap.Cameras.SVBony.dll`, `SharpCap.Cameras.QHY.dll`, `SharpCap.Cameras.P1.dll`, `SharpCap.Cameras.Fake.dll`, `SharpCap.Interfaces.dll`, `DefaultCaptureProfiles/*.ini`, and `LanguageFiles/*.json`). Only values locked inside the encrypted `SharpCap.app.dat` bundle are marked `estimated`.

## 1. Native Image Processing & Focus Analysis (`SharpCap.StarDetector.dll`, ImageBase `0x180000000`)

- **Overexposure / Clipping Mask (`MaskOverexposed`)**:
  - Addresses: Export `0x1814D9BC0` -> wrapper `0x1814DCBF0` -> implementation `0x1814E6900`.
  - Exact constants: threshold = **`0.99`** (`99.0%` of full scale: `>= 252.45` -> `253` for 8-bit, `>= 64880` for 16-bit), 16-bit-to-8-bit normalization factor = **`0.00390625`** (`1/256`), supported channel counts = `1, 3, 4`, bit depths = `8, 16` unsigned.
- **Planetary / Lunar Edge-Contrast Focus (`ContrastFocusScore`)**:
  - Addresses: Export `0x1814D8F90` -> `0x1814DA770`, scaling `calc_scaling` @ `0x1814DEB90`, worker @ `0x1814D5B90`.
  - Exact constants: depth normalizers = `255.0` (u8), `127.0` (i8), `32767.0` (i16), `0.00390625` (`1/256` for u16 -> u8), unit scale `1.0`.
  - Formula: Normalizes frame into 8-bit luminance via `1/256` scaling for 16-bit data and evaluates gradient contrast energy across active non-sky pixels (`estimated` Sobel/Tenengrad kernel inside OpenCV worker).
- **Planet Auto-Centering (`Centroid`)**:
  - Addresses: Export `0x1814D91E0` -> `0x1814DB1B0` -> worker `0x1814C5F20`.
  - Exact constants: 16-bit scaling factor = **`0.00390625`** (`1/256`). Computes intensity-weighted `(cx, cy)` centroid above sky threshold (`18%` of peak, `estimated`) to recenter the recording CutOut box.
- **Multi-Star FWHM Detection (`DetectStars` / `NewDetectStars`)**:
  - Addresses: Export `0x1814D9010` -> `0x1814DAB10`, Export `0x1814D9620` -> `0x1814DBA80` -> `0x1814EB990` / `0x1814EB230`.
  - Exact constants: intensity normalizers `0.00390625` (`1/256`) and `0.00392157` (`1/255`), epsilon floor **`1e-6`**, FWHM radial multiplier = **`2.0`**, detection sigma = `4.0` (`estimated`).
- **Bahtinov Mask Spike Detection (`DetectLines`)**:
  - Addresses: Export `0x1814D99A0` -> `0x1814DC730` -> worker `0x1814E3C20`.
  - Computes 3-spike diffraction symmetry (`0°`, `±20°`) to measure focus offset in pixels (`in_focus` when `|error| < 0.75 px`, `estimated`).
- **Gamma LUT (`ApplyGamma`)**:
  - Addresses: Export `0x1814D9080` -> `0x1814DAC30` -> LUT builder `0x1814E5BC0`.
  - Exact constants: LUT epsilon floor = **`1.5e-5`**, 256-entry 8-bit LUT mapping `pow(clamp(v/255, 1.5e-5, 1.0), 1/gamma) * 255`.
- **Debayer (`Debayer`)**:
  - Addresses: Export `0x1814D9760` -> `0x1814DC0C0` -> SIMD dispatch `0x1814CC590` (`SSE8`, `SSE16`, `AVX8`).
  - Supports `RGGB`, `BGGR`, `GRBG`, `GBRG` for both 8-bit and 16-bit raw frames.

## 2. Camera Controls, Exposure & ROI Alignment (`.NET Camera Adapters`)

- **Exposure Range & Scaling (`SharpCap.Cameras.QHY.dll`)**:
  - `ExposureFeature::.ctor` (`tok=0x06000097`, `rva=0x00333C`): min exposure = **`0.001 ms` (`1 µs`)**, max exposure = **`600000.0 ms` (`600 s`)**, default = `50.0 ms`, slider curve exponent = **`0.36`**.
  - `ExposureFeature::GetScaleFactor` (`tok=0x06000098`, `rva=0x0033CF`): **`1000`** (`µs/ms`).
  - `QHYCameraProxy::ExposureOnBeforeChange` (`tok=0x06000191`, `rva=0x006199`): long/still transition = **`2000.0 ms`** (`1000.0 ms` UI short/long toggle boundary from `LanguageFiles/Controls_es.json`).
  - `OffsetFeature::Refresh` (`tok=0x06000113`, `rva=0x0043D3`): 8-bit offset max = `256`, 12-bit offset max = `4096`.
- **ZWO ASI Still/Video & ROI Alignment (`SharpCap.Cameras.ASI.dll`)**:
  - `StartExposure` (`tok=0x06000032`, `rva=0x004210`): exposure thresholds `1000.0 ms` / `2000.0 ms`, timeout margin `500 ms`.
  - `GetUnbinnedWidthMultiple` (`tok=0x0600005C`, `rva=0x004C00`) & `GetUnbinnedHeightMultiple` (`tok=0x0600005D`, `rva=0x004C7C`): ROI width aligned to multiple of **`8`**, height aligned to multiple of **`2`** (preserving Bayer parity & USB3 DMA stride).
- **Player One Retry & Neutral WB (`SharpCap.Cameras.P1.dll`)**:
  - `GrabFrame` (`tok=0x06000111`, `rva=0x003DF4`): read timeout `20000.0 ms`, max retries `5`.
  - `StartExposureWithRetry` (`tok=0x06000112`, `rva=0x004148`): retry delay `200 ms`.
  - `ColourBalancePropertyControl::FixLoadedValue` (`tok=0x06000122`, `rva=0x004470`): neutral midpoint `50`.
- **UVC / DirectShow Exposure & Frame Rate (`SharpCap.Cameras.NewDirectShow.dll`)**:
  - `get_ExposureMs` / `set_ExposureMs` (`tok=0x060000AA`, `rva=0x003C8B` / `0x003CB0`): power-of-two exposure mapping `2.0^val * 1000.0` ms (mapped on Linux to V4L2 `V4L2_CID_EXPOSURE_ABSOLUTE` 100 µs units).
  - `GetFrameRate` (`tok=0x06000199`, `rva=0x006B28`): `10_000_000.0` ticks/sec frame-interval conversion.
- **ASCOM / Distributed Camera Exposure & Readout Timeouts (`SharpCap.Cameras.ASCOMCamera.dll`)**:
  - `GetMinimumExposure` (`tok=0x060001E3`, `rva=0x004C10`): floor **`1e-6 s` (`1 µs`)**.
  - `GetMaximumExposure` (`tok=0x060001E4`, `rva=0x004CD0`): fallback max **`1000.0 s`**.
  - `GrabFrame` (`tok=0x060001F8`, `rva=0x005AE0`): frame readout timeout margin **`10_000 ms` (`10 s`)** (applied to our Linux INDI BLOB exposure readout loop).
- **Planetary & Deep-Sky Default Profiles (`DefaultCaptureProfiles/*.ini`)**:
  - Planetary High Speed: `Exposure=15.0 ms`, `Gain=60`, `Colour Space=RAW8`, `Binning=1`, `WB R/G/B=157/128/226`, `Gamma=1.0`, `Contrast=50`, `Saturation=50`, `Black Level=0`.
  - Deep-Sky Long Exposure: `Exposure=10.0 s`, `Gain=203`, `Colour Space=RAW16`, `Black Level=20`.
- **Simulated Cameras (`SharpCap.Cameras.Fake.dll`)**:
  - `ApplyExposure8` (`tok=0x06000018`, `rva=0x00325C`): max clamp `255.0`; `ApplyExposure16` (`tok=0x06000019`, `rva=0x003298`): max clamp `65535.0`.
  - `AddDarkNoise` (`tok=0x0600001D`, `rva=0x003544`): clamped to `255` (8-bit) / `65535` (16-bit).
  - `FakeMoonSunCamera::CalculateFOV` (`tok=0x0600004B`, `rva=0x00441C`): pixel size `3.75 µm`.

## 3. Capture Formats, Ring Buffer & WinJUPOS Metadata

- **SER v3**: `178`-byte header (`LUCAM-RECORDER`, `ColorID`: `0=MONO`, `8=RGGB`, `9=GRBG`, `10=GBRG`, `11=BGGR`, `100=RGB`), `LittleEndian=1`, `8/16`-bit payload, per-frame `i64` 100-ns UTC trailer (`unix_epoch_ticks = 621355968000000000`).
- **FITS**: `2880`-byte blocks, `BITPIX=8/16` (`BZERO=32768`, `BSCALE=1` for unsigned 16-bit), `NAXIS=2/3`.
- **AVI**: Uncompressed 24-bit BGR RIFF/AVI with `idx1` index.
- **RAM Ring Buffer**: Default `256 MB` (`estimated`), asynchronous writer thread decoupling acquisition from disk I/O.
- **Ideal Planetary Exposure Histogram Band**: `50%–75%` peak fill, clipping warning at `>= 99.0%` (`0x1814E6900`).
