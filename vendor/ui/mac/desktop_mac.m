// The desktop around a window on macOS (pkg/ui/mac/desktop_mac.m): open and save panels, the light
// or dark appearance and the installed font families, with the contract of linux/desktop_linux.c.
// Written without a Mac at hand: never compiled or run.
#import <AppKit/AppKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include "../ui_host_abi.h"
#include <errno.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

uint64_t blood_ui_read_answer(int32_t fd, uint8_t *out, uint64_t cap) {
    uint64_t n = 0uLL;
    if (fd < 0) return 0uLL;
    for (;;) {
        uint8_t spill[256];
        bool room = out && n < cap;
        ssize_t rd = read(fd, room ? out + n : spill, room ? (size_t)(cap - n) : sizeof(spill));
        if (rd < 0 && errno == EINTR) continue;
        if (rd <= 0) break;
        if (room) n += (uint64_t)rd;
    }
    close(fd);
    return n;
}

static bool pair(int p[2]) {
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, p) != 0) return false;
    int one = 1;
    for (int i = 0; i < 2; i++) {
        (void)fcntl(p[i], F_SETFD, FD_CLOEXEC);
        (void)setsockopt(p[i], SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    }
    return true;
}

static uint64_t scheme_now(void) {
    NSAppearanceName name = [NSApp.effectiveAppearance bestMatchFromAppearancesWithNames:@[ NSAppearanceNameAqua, NSAppearanceNameDarkAqua ]];
    return [name isEqualToString:NSAppearanceNameDarkAqua] ? 1uLL : 2uLL;
}

uint64_t blood_ui_color_scheme(void) {
    @autoreleasepool { return scheme_now(); }
}

uint64_t blood_ui_reduce_motion(void) {
    @autoreleasepool { return [NSWorkspace sharedWorkspace].accessibilityDisplayShouldReduceMotion ? 1uLL : 0uLL; }
}

int32_t blood_ui_watch_color_scheme(void) {
    int p[2];
    if (!pair(p)) return -1;
    (void)fcntl(p[0], F_SETFL, O_NONBLOCK);
    int fd = p[1];
    [[NSDistributedNotificationCenter defaultCenter] addObserverForName:@"AppleInterfaceThemeChangedNotification" object:nil
        queue:[NSOperationQueue mainQueue] usingBlock:^(NSNotification *note) {
            (void)note;
            char b = (char)('0' + scheme_now());
            (void)write(fd, &b, 1);
        }];
    return p[0];
}

uint64_t blood_ui_read_color_scheme(int32_t fd) {
    uint8_t got[64];
    uint64_t last = 3uLL;
    for (ssize_t rd; (rd = read(fd, got, sizeof(got))) > 0;) last = (uint64_t)(got[rd - 1] - (uint8_t)48);
    return last;
}

uint64_t blood_ui_font_families(uint8_t *out, uint64_t cap) {
    @autoreleasepool {
        NSFontManager *fm = [NSFontManager sharedFontManager];
        uint64_t need = 0uLL;
        for (NSString *family in [fm.availableFontFamilies sortedArrayUsingSelector:@selector(caseInsensitiveCompare:)]) {
            NSFont *font = [fm fontWithFamily:family traits:0 weight:5 size:12.0];
            NSData *line = [[NSString stringWithFormat:@"%@%@\n", font.fixedPitch ? @"m" : @"p", family] dataUsingEncoding:NSUTF8StringEncoding];
            if (out && need + line.length <= cap) memcpy(out + need, line.bytes, line.length);
            need += line.length;
        }
        return need;
    }
}

static NSString *text_of(const uint8_t *s, uint64_t n) {
    return n > 0uLL ? ([[NSString alloc] initWithBytes:s length:(NSUInteger)n encoding:NSUTF8StringEncoding] ?: @"") : @"";
}

int32_t blood_ui_file_dialog(
    uint64_t host, uint32_t kind,
    const uint8_t *title, uint64_t title_len, const uint8_t *name, uint64_t name_len,
    const uint8_t *dir, uint64_t dir_len, const uint8_t *filters, uint64_t filters_len
) {
    (void)host;
    int p[2];
    if (kind > 3u || !pair(p)) return -1;
    int fd = p[1];
    @autoreleasepool {
        NSSavePanel *panel = kind == 2u ? [NSSavePanel savePanel] : [NSOpenPanel openPanel];
        panel.message = text_of(title, title_len);
        if (dir_len > 0uLL) panel.directoryURL = [NSURL fileURLWithPath:text_of(dir, dir_len)];
        if (kind == 2u) {
            panel.nameFieldStringValue = text_of(name, name_len);
        } else {
            NSOpenPanel *open = (NSOpenPanel *)panel;
            open.allowsMultipleSelection = kind == 1u;
            open.canChooseFiles = kind != 3u;
            open.canChooseDirectories = kind == 3u;
        }
        // One panel shows one set of types: every filter's extensions together, unless one takes all.
        NSMutableArray<UTType *> *types = [NSMutableArray array];
        bool all = false;
        for (NSString *line in [text_of(filters, filters_len) componentsSeparatedByString:@"\n"]) {
            NSArray<NSString *> *half = [line componentsSeparatedByString:@"\t"];
            if (half.count < 2) continue;
            for (NSString *glob in [half[1] componentsSeparatedByString:@" "]) {
                if (![glob hasPrefix:@"*."]) { all = true; continue; }
                UTType *t = [UTType typeWithFilenameExtension:[glob substringFromIndex:2]];
                if (t) [types addObject:t];
            }
        }
        if (!all && types.count > 0) panel.allowedContentTypes = types;
        [panel beginWithCompletionHandler:^(NSModalResponse r) {
            NSMutableData *answer = [NSMutableData dataWithBytes:r == NSModalResponseOK ? "k" : "c" length:1];
            if (r == NSModalResponseOK) {
                NSArray<NSURL *> *urls = kind == 2u ? (panel.URL ? @[ panel.URL ] : @[]) : ((NSOpenPanel *)panel).URLs;
                for (NSURL *u in urls) {
                    const char *path = u.fileSystemRepresentation;
                    [answer appendBytes:path length:strlen(path) + 1u];
                }
            }
            (void)write(fd, answer.bytes, answer.length);
            close(fd);
        }];
    }
    return p[0];
}
