{
  lib,
  rustPlatform,
  pkg-config,
  fontconfig,
  freetype,
  libxkbcommon,
  wayland,
  vulkan-loader,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxrandr,
  src,
  # false builds only the command line and the MCP server, for servers and
  # other machines with no display.
  gui ? true,
}:

let
  # GPUI loads these with dlopen when the window opens, so they go on the
  # binary's rpath rather than its link line. The command line and the MCP
  # server never touch them.
  runtimeLibs = [
    libxkbcommon
    wayland
    vulkan-loader
    libx11
    libxcb
    libxcursor
    libxi
    libxrandr
  ];
in
rustPlatform.buildRustPackage {
  pname = if gui then "shokai" else "shokai-cli";
  version = (lib.importTOML (src + "/Cargo.toml")).package.version;

  inherit src;
  cargoLock.lockFile = src + "/Cargo.lock";

  nativeBuildInputs = [ pkg-config ];
  buildInputs = lib.optionals gui (
    [
      fontconfig
      freetype
    ]
    ++ runtimeLibs
  );

  buildNoDefaultFeatures = !gui;

  # The release profile's fat LTO and single codegen unit make the last step
  # long and single-threaded. They pay off in a UI that redraws at frame rate,
  # not in a command line, so that build trades them for a faster compile.
  env = lib.optionalAttrs (!gui) {
    CARGO_PROFILE_RELEASE_LTO = "thin";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
  };

  # There are no tests yet.
  doCheck = false;

  postInstall = lib.optionalString gui ''
    install -Dm644 packaging/linux/shokai.desktop $out/share/applications/shokai.desktop
    install -Dm644 packaging/linux/shokai.png $out/share/icons/hicolor/1024x1024/apps/shokai.png
  '';

  postFixup = lib.optionalString gui ''
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibs} $out/bin/shokai
  '';

  passthru = { inherit runtimeLibs; };

  meta = {
    description = "A fast, native database client with a command line and an MCP server";
    homepage = "https://github.com/vncsalencar/shokai";
    license = lib.licenses.mit;
    mainProgram = "shokai";
    platforms = lib.platforms.linux;
  };
}
