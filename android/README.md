# AGIW Android monitor

The Android monitor is a read-only source preview, version 1.1.0. It is not a store package, and physical-device acceptance has not been established.

The app displays a supplied monitor sample. Missing, malformed, or stale values stay unknown. It does not start desktop observers, open tunnels, change firewall settings, or request model actions. The status widget displays the last sample saved by the app; it does not create a network connection.

The interface uses the bundled regular and semibold Inter fonts. Their SIL Open Font License 1.1 text and copyright notice ship at `app/src/main/assets/licenses/Inter-OFL-1.1.txt`.

## Build a debug APK

Use JDK 17 and Android SDK platform 35 with build tools 35.0.0, as pinned in Gradle. From this directory:

```sh
sdkmanager "platforms;android-35" "build-tools;35.0.0"
./gradlew assembleDebug --no-daemon
```

The debug APK is a local build artifact. It is not a store package or physical-device acceptance result.
