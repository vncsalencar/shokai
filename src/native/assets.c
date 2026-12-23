// Files built into the program: themes and the colour names they may use.
#include "shk.h"

static const char ayu[] = {
#embed "../../assets/themes/ayu.json"
};
static const char catppuccin[] = {
#embed "../../assets/themes/catppuccin.json"
};
static const char everforest[] = {
#embed "../../assets/themes/everforest.json"
};
static const char flexoki[] = {
#embed "../../assets/themes/flexoki.json"
};
static const char gruvbox[] = {
#embed "../../assets/themes/gruvbox.json"
};
static const char macos_classic[] = {
#embed "../../assets/themes/macos-classic.json"
};
static const char solarized[] = {
#embed "../../assets/themes/solarized.json"
};
static const char tokyonight[] = {
#embed "../../assets/themes/tokyonight.json"
};
static const char default_theme[] = {
#embed "../assets/default-theme.json"
};
static const char palette[] = {
#embed "../assets/palette.txt"
};

static const char icons[] = {
#embed "../assets/icons.txt"
};

#define FILE_OF(name) {#name, name, sizeof name}
static const struct { const char *name, *text; size_t len; } files[] = {
    FILE_OF(ayu), FILE_OF(catppuccin), FILE_OF(everforest), FILE_OF(flexoki), FILE_OF(gruvbox),
    FILE_OF(macos_classic), FILE_OF(solarized), FILE_OF(tokyonight), FILE_OF(default_theme), FILE_OF(palette), FILE_OF(icons),
};

// A built-in file's text, empty when there is none of that name.
int64_t shk_asset(const uint8_t *name, size_t name_len, uint8_t *out, size_t cap) {
    for (size_t i = 0; i < sizeof files / sizeof *files; i++)
        if (strlen(files[i].name) == name_len && !memcmp(files[i].name, name, name_len))
            return shk_out(files[i].text, files[i].len, out, cap);
    return 0;
}
