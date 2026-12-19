# Releasing

Steps that need the maintainer's accounts. Nothing here runs automatically.

## Homebrew (build from source)

1. Create a tap repository named `homebrew-tap` under the GitHub account.
2. Copy `packaging/homebrew/swarmwatch.rb` to `Formula/swarmwatch.rb` in it.
3. Users install and start it with:

   ```sh
   brew install --HEAD RenKoya1/tap/swarmwatch
   brew services start swarmwatch
   ```

For a stable (non-HEAD) formula, tag a release (`git tag v0.1.0 && git push origin v0.1.0`), then add to the formula:

```ruby
url "https://github.com/RenKoya1/swarmwatch/archive/refs/tags/v0.1.0.tar.gz"
sha256 "<shasum -a 256 of that tarball>"
```

## Signed app

`scripts/bundle-app.sh` builds `target/swarmwatch.app` and a zip. Without `SIGN_IDENTITY` it is signed ad hoc and runs only on the Mac that built it. To hand it to others:

1. Sign with a Developer ID Application certificate:

   ```sh
   SIGN_IDENTITY="Developer ID Application: <name> (<team id>)" scripts/bundle-app.sh
   ```

2. Notarize and staple (an app-specific password or notarytool keychain profile is needed):

   ```sh
   xcrun notarytool submit target/swarmwatch-<version>-macos-arm64.zip --keychain-profile <profile> --wait
   xcrun stapler staple target/swarmwatch.app
   ```

   Zip the stapled app again with `ditto -c -k --keepParent target/swarmwatch.app <zip>`.

3. Publish it: `gh release create v<version> <zip> --title v<version>`.

4. Optionally add a cask to the tap (`Casks/swarmwatch.rb`) pointing at that zip with its `sha256`.

From an app bundle, `swarmwatch.app/Contents/MacOS/swarmwatch install-agent` writes the LaunchAgent with the bundle's path.
