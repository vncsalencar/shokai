// The desktop's libraries, loaded when a window first needs them, so a program that may never open
// one starts without them and runs where they aren't installed. Define UI_LAZY_GPU, UI_LAZY_TEXT or
// UI_LAZY_DBUS before including this; the functions are then called as usual, and one that isn't
// listed below fails to link. Wayland, XCB and xkbcommon are small and stay linked.
#pragma once
#include "ui_linux.h"

#ifdef UI_LAZY_GPU
#include <webgpu/webgpu.h>
#include <webgpu/wgpu.h>
#define UI_GPU_FUNCTIONS(X) \
    X(wgpuAdapterRelease) X(wgpuAdapterRequestDevice) X(wgpuBindGroupLayoutRelease) \
    X(wgpuBindGroupRelease) X(wgpuBufferGetConstMappedRange) X(wgpuBufferGetSize) X(wgpuBufferMapAsync) \
    X(wgpuBufferRelease) X(wgpuBufferUnmap) X(wgpuCommandBufferRelease) \
    X(wgpuCommandEncoderBeginRenderPass) X(wgpuCommandEncoderCopyTextureToBuffer) \
    X(wgpuCommandEncoderFinish) X(wgpuCommandEncoderRelease) X(wgpuCreateInstance) \
    X(wgpuDeviceCreateBindGroup) X(wgpuDeviceCreateBindGroupLayout) X(wgpuDeviceCreateBuffer) \
    X(wgpuDeviceCreateCommandEncoder) X(wgpuDeviceCreatePipelineLayout) \
    X(wgpuDeviceCreateRenderPipeline) X(wgpuDeviceCreateSampler) X(wgpuDeviceCreateShaderModule) \
    X(wgpuDeviceCreateTexture) X(wgpuDeviceGetQueue) X(wgpuDevicePoll) X(wgpuDeviceRelease) \
    X(wgpuInstanceAddRef) X(wgpuInstanceCreateSurface) X(wgpuInstanceProcessEvents) \
    X(wgpuInstanceRelease) X(wgpuInstanceRequestAdapter) X(wgpuPipelineLayoutRelease) \
    X(wgpuQueueRelease) X(wgpuQueueSubmit) X(wgpuQueueWriteBuffer) X(wgpuQueueWriteTexture) \
    X(wgpuRenderPassEncoderDraw) X(wgpuRenderPassEncoderEnd) X(wgpuRenderPassEncoderRelease) \
    X(wgpuRenderPassEncoderSetBindGroup) X(wgpuRenderPassEncoderSetPipeline) \
    X(wgpuRenderPipelineRelease) X(wgpuSamplerRelease) X(wgpuShaderModuleRelease) \
    X(wgpuSurfaceCapabilitiesFreeMembers) X(wgpuSurfaceConfigure) X(wgpuSurfaceGetCapabilities) \
    X(wgpuSurfaceGetCurrentTexture) X(wgpuSurfacePresent) X(wgpuSurfaceRelease) \
    X(wgpuSurfaceUnconfigure) X(wgpuTextureCreateView) X(wgpuTextureRelease) X(wgpuTextureViewRelease)
typedef struct {
#define X(name) __typeof__(name) *name;
    UI_GPU_FUNCTIONS(X)
#undef X
} UiGpuApi;
// Whether the libraries are there; the reason goes to standard error.
bool ui_lazy_gpu_ready(void);
const UiGpuApi *ui_lazy_gpu(void);
#ifndef UI_LAZY_LOADER
#define wgpuAdapterRelease ui_lazy_gpu()->wgpuAdapterRelease
#define wgpuAdapterRequestDevice ui_lazy_gpu()->wgpuAdapterRequestDevice
#define wgpuBindGroupLayoutRelease ui_lazy_gpu()->wgpuBindGroupLayoutRelease
#define wgpuBindGroupRelease ui_lazy_gpu()->wgpuBindGroupRelease
#define wgpuBufferGetConstMappedRange ui_lazy_gpu()->wgpuBufferGetConstMappedRange
#define wgpuBufferGetSize ui_lazy_gpu()->wgpuBufferGetSize
#define wgpuBufferMapAsync ui_lazy_gpu()->wgpuBufferMapAsync
#define wgpuBufferRelease ui_lazy_gpu()->wgpuBufferRelease
#define wgpuBufferUnmap ui_lazy_gpu()->wgpuBufferUnmap
#define wgpuCommandBufferRelease ui_lazy_gpu()->wgpuCommandBufferRelease
#define wgpuCommandEncoderBeginRenderPass ui_lazy_gpu()->wgpuCommandEncoderBeginRenderPass
#define wgpuCommandEncoderCopyTextureToBuffer ui_lazy_gpu()->wgpuCommandEncoderCopyTextureToBuffer
#define wgpuCommandEncoderFinish ui_lazy_gpu()->wgpuCommandEncoderFinish
#define wgpuCommandEncoderRelease ui_lazy_gpu()->wgpuCommandEncoderRelease
#define wgpuCreateInstance ui_lazy_gpu()->wgpuCreateInstance
#define wgpuDeviceCreateBindGroup ui_lazy_gpu()->wgpuDeviceCreateBindGroup
#define wgpuDeviceCreateBindGroupLayout ui_lazy_gpu()->wgpuDeviceCreateBindGroupLayout
#define wgpuDeviceCreateBuffer ui_lazy_gpu()->wgpuDeviceCreateBuffer
#define wgpuDeviceCreateCommandEncoder ui_lazy_gpu()->wgpuDeviceCreateCommandEncoder
#define wgpuDeviceCreatePipelineLayout ui_lazy_gpu()->wgpuDeviceCreatePipelineLayout
#define wgpuDeviceCreateRenderPipeline ui_lazy_gpu()->wgpuDeviceCreateRenderPipeline
#define wgpuDeviceCreateSampler ui_lazy_gpu()->wgpuDeviceCreateSampler
#define wgpuDeviceCreateShaderModule ui_lazy_gpu()->wgpuDeviceCreateShaderModule
#define wgpuDeviceCreateTexture ui_lazy_gpu()->wgpuDeviceCreateTexture
#define wgpuDeviceGetQueue ui_lazy_gpu()->wgpuDeviceGetQueue
#define wgpuDevicePoll ui_lazy_gpu()->wgpuDevicePoll
#define wgpuDeviceRelease ui_lazy_gpu()->wgpuDeviceRelease
#define wgpuInstanceAddRef ui_lazy_gpu()->wgpuInstanceAddRef
#define wgpuInstanceCreateSurface ui_lazy_gpu()->wgpuInstanceCreateSurface
#define wgpuInstanceProcessEvents ui_lazy_gpu()->wgpuInstanceProcessEvents
#define wgpuInstanceRelease ui_lazy_gpu()->wgpuInstanceRelease
#define wgpuInstanceRequestAdapter ui_lazy_gpu()->wgpuInstanceRequestAdapter
#define wgpuPipelineLayoutRelease ui_lazy_gpu()->wgpuPipelineLayoutRelease
#define wgpuQueueRelease ui_lazy_gpu()->wgpuQueueRelease
#define wgpuQueueSubmit ui_lazy_gpu()->wgpuQueueSubmit
#define wgpuQueueWriteBuffer ui_lazy_gpu()->wgpuQueueWriteBuffer
#define wgpuQueueWriteTexture ui_lazy_gpu()->wgpuQueueWriteTexture
#define wgpuRenderPassEncoderDraw ui_lazy_gpu()->wgpuRenderPassEncoderDraw
#define wgpuRenderPassEncoderEnd ui_lazy_gpu()->wgpuRenderPassEncoderEnd
#define wgpuRenderPassEncoderRelease ui_lazy_gpu()->wgpuRenderPassEncoderRelease
#define wgpuRenderPassEncoderSetBindGroup ui_lazy_gpu()->wgpuRenderPassEncoderSetBindGroup
#define wgpuRenderPassEncoderSetPipeline ui_lazy_gpu()->wgpuRenderPassEncoderSetPipeline
#define wgpuRenderPipelineRelease ui_lazy_gpu()->wgpuRenderPipelineRelease
#define wgpuSamplerRelease ui_lazy_gpu()->wgpuSamplerRelease
#define wgpuShaderModuleRelease ui_lazy_gpu()->wgpuShaderModuleRelease
#define wgpuSurfaceCapabilitiesFreeMembers ui_lazy_gpu()->wgpuSurfaceCapabilitiesFreeMembers
#define wgpuSurfaceConfigure ui_lazy_gpu()->wgpuSurfaceConfigure
#define wgpuSurfaceGetCapabilities ui_lazy_gpu()->wgpuSurfaceGetCapabilities
#define wgpuSurfaceGetCurrentTexture ui_lazy_gpu()->wgpuSurfaceGetCurrentTexture
#define wgpuSurfacePresent ui_lazy_gpu()->wgpuSurfacePresent
#define wgpuSurfaceRelease ui_lazy_gpu()->wgpuSurfaceRelease
#define wgpuSurfaceUnconfigure ui_lazy_gpu()->wgpuSurfaceUnconfigure
#define wgpuTextureCreateView ui_lazy_gpu()->wgpuTextureCreateView
#define wgpuTextureRelease ui_lazy_gpu()->wgpuTextureRelease
#define wgpuTextureViewRelease ui_lazy_gpu()->wgpuTextureViewRelease
#endif
#endif

#ifdef UI_LAZY_TEXT
#include <fontconfig/fontconfig.h>
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_TRUETYPE_TABLES_H
#include <hb.h>
#include <hb-ft.h>
#define UI_TEXT_FUNCTIONS_1(X) \
    X(hb_buffer_add_utf8) X(hb_buffer_allocation_successful) X(hb_buffer_clear_contents) \
    X(hb_buffer_create) X(hb_buffer_destroy) X(hb_buffer_get_glyph_infos) \
    X(hb_buffer_get_glyph_positions) X(hb_buffer_guess_segment_properties) X(hb_font_destroy) \
    X(hb_ft_font_create_referenced) X(hb_shape)
#define UI_TEXT_FUNCTIONS_2(X) \
    X(FcCharSetAddChar) X(FcCharSetCreate) X(FcCharSetDestroy) X(FcCharSetHasChar) X(FcConfigSubstitute) \
    X(FcDefaultSubstitute) X(FcFontList) X(FcFontMatch) X(FcFontSetDestroy) X(FcInit) \
    X(FcObjectSetBuild) X(FcObjectSetDestroy) X(FcPatternAddBool) X(FcPatternAddCharSet) \
    X(FcPatternAddInteger) X(FcPatternAddString) X(FcPatternCreate) X(FcPatternDestroy) \
    X(FcPatternGetCharSet) X(FcPatternGetInteger) X(FcPatternGetString)
#define UI_TEXT_FUNCTIONS_3(X) \
    X(FT_Done_Face) X(FT_Done_FreeType) X(FT_Get_Char_Index) X(FT_Get_Sfnt_Table) X(FT_Init_FreeType) \
    X(FT_Load_Glyph) X(FT_MulFix) X(FT_New_Face) X(FT_Render_Glyph) X(FT_Select_Size) \
    X(FT_Set_Char_Size) X(FT_Set_Transform)
typedef struct {
#define X(name) __typeof__(name) *name;
    UI_TEXT_FUNCTIONS_1(X)
    UI_TEXT_FUNCTIONS_2(X)
    UI_TEXT_FUNCTIONS_3(X)
#undef X
} UiTextApi;
// Whether the libraries are there; the reason goes to standard error.
bool ui_lazy_text_ready(void);
const UiTextApi *ui_lazy_text(void);
#ifndef UI_LAZY_LOADER
#define hb_buffer_add_utf8 ui_lazy_text()->hb_buffer_add_utf8
#define hb_buffer_allocation_successful ui_lazy_text()->hb_buffer_allocation_successful
#define hb_buffer_clear_contents ui_lazy_text()->hb_buffer_clear_contents
#define hb_buffer_create ui_lazy_text()->hb_buffer_create
#define hb_buffer_destroy ui_lazy_text()->hb_buffer_destroy
#define hb_buffer_get_glyph_infos ui_lazy_text()->hb_buffer_get_glyph_infos
#define hb_buffer_get_glyph_positions ui_lazy_text()->hb_buffer_get_glyph_positions
#define hb_buffer_guess_segment_properties ui_lazy_text()->hb_buffer_guess_segment_properties
#define hb_font_destroy ui_lazy_text()->hb_font_destroy
#define hb_ft_font_create_referenced ui_lazy_text()->hb_ft_font_create_referenced
#define hb_shape ui_lazy_text()->hb_shape
#define FcCharSetAddChar ui_lazy_text()->FcCharSetAddChar
#define FcCharSetCreate ui_lazy_text()->FcCharSetCreate
#define FcCharSetDestroy ui_lazy_text()->FcCharSetDestroy
#define FcCharSetHasChar ui_lazy_text()->FcCharSetHasChar
#define FcConfigSubstitute ui_lazy_text()->FcConfigSubstitute
#define FcDefaultSubstitute ui_lazy_text()->FcDefaultSubstitute
#define FcFontList ui_lazy_text()->FcFontList
#define FcFontMatch ui_lazy_text()->FcFontMatch
#define FcFontSetDestroy ui_lazy_text()->FcFontSetDestroy
#define FcInit ui_lazy_text()->FcInit
#define FcObjectSetBuild ui_lazy_text()->FcObjectSetBuild
#define FcObjectSetDestroy ui_lazy_text()->FcObjectSetDestroy
#define FcPatternAddBool ui_lazy_text()->FcPatternAddBool
#define FcPatternAddCharSet ui_lazy_text()->FcPatternAddCharSet
#define FcPatternAddInteger ui_lazy_text()->FcPatternAddInteger
#define FcPatternAddString ui_lazy_text()->FcPatternAddString
#define FcPatternCreate ui_lazy_text()->FcPatternCreate
#define FcPatternDestroy ui_lazy_text()->FcPatternDestroy
#define FcPatternGetCharSet ui_lazy_text()->FcPatternGetCharSet
#define FcPatternGetInteger ui_lazy_text()->FcPatternGetInteger
#define FcPatternGetString ui_lazy_text()->FcPatternGetString
#define FT_Done_Face ui_lazy_text()->FT_Done_Face
#define FT_Done_FreeType ui_lazy_text()->FT_Done_FreeType
#define FT_Get_Char_Index ui_lazy_text()->FT_Get_Char_Index
#define FT_Get_Sfnt_Table ui_lazy_text()->FT_Get_Sfnt_Table
#define FT_Init_FreeType ui_lazy_text()->FT_Init_FreeType
#define FT_Load_Glyph ui_lazy_text()->FT_Load_Glyph
#define FT_MulFix ui_lazy_text()->FT_MulFix
#define FT_New_Face ui_lazy_text()->FT_New_Face
#define FT_Render_Glyph ui_lazy_text()->FT_Render_Glyph
#define FT_Select_Size ui_lazy_text()->FT_Select_Size
#define FT_Set_Char_Size ui_lazy_text()->FT_Set_Char_Size
#define FT_Set_Transform ui_lazy_text()->FT_Set_Transform
#endif
#endif

#ifdef UI_LAZY_DBUS
#include <dbus/dbus.h>
#define UI_DBUS_FUNCTIONS(X) \
    X(dbus_bus_add_match) X(dbus_bus_get_private) X(dbus_bus_get_unique_name) X(dbus_connection_close) \
    X(dbus_connection_pop_message) X(dbus_connection_read_write) \
    X(dbus_connection_send_with_reply_and_block) X(dbus_connection_set_exit_on_disconnect) \
    X(dbus_connection_unref) X(dbus_error_free) X(dbus_error_has_name) X(dbus_error_init) \
    X(dbus_message_append_args) X(dbus_message_get_args) X(dbus_message_has_path) \
    X(dbus_message_is_signal) X(dbus_message_iter_append_basic) X(dbus_message_iter_append_fixed_array) \
    X(dbus_message_iter_close_container) X(dbus_message_iter_get_arg_type) \
    X(dbus_message_iter_get_basic) X(dbus_message_iter_init) X(dbus_message_iter_init_append) \
    X(dbus_message_iter_next) X(dbus_message_iter_open_container) X(dbus_message_iter_recurse) \
    X(dbus_message_new_method_call) X(dbus_message_unref) X(dbus_threads_init_default)
typedef struct {
#define X(name) __typeof__(name) *name;
    UI_DBUS_FUNCTIONS(X)
#undef X
} UiDbusApi;
// Whether the libraries are there; the reason goes to standard error.
bool ui_lazy_dbus_ready(void);
const UiDbusApi *ui_lazy_dbus(void);
#ifndef UI_LAZY_LOADER
#define dbus_bus_add_match ui_lazy_dbus()->dbus_bus_add_match
#define dbus_bus_get_private ui_lazy_dbus()->dbus_bus_get_private
#define dbus_bus_get_unique_name ui_lazy_dbus()->dbus_bus_get_unique_name
#define dbus_connection_close ui_lazy_dbus()->dbus_connection_close
#define dbus_connection_pop_message ui_lazy_dbus()->dbus_connection_pop_message
#define dbus_connection_read_write ui_lazy_dbus()->dbus_connection_read_write
#define dbus_connection_send_with_reply_and_block ui_lazy_dbus()->dbus_connection_send_with_reply_and_block
#define dbus_connection_set_exit_on_disconnect ui_lazy_dbus()->dbus_connection_set_exit_on_disconnect
#define dbus_connection_unref ui_lazy_dbus()->dbus_connection_unref
#define dbus_error_free ui_lazy_dbus()->dbus_error_free
#define dbus_error_has_name ui_lazy_dbus()->dbus_error_has_name
#define dbus_error_init ui_lazy_dbus()->dbus_error_init
#define dbus_message_append_args ui_lazy_dbus()->dbus_message_append_args
#define dbus_message_get_args ui_lazy_dbus()->dbus_message_get_args
#define dbus_message_has_path ui_lazy_dbus()->dbus_message_has_path
#define dbus_message_is_signal ui_lazy_dbus()->dbus_message_is_signal
#define dbus_message_iter_append_basic ui_lazy_dbus()->dbus_message_iter_append_basic
#define dbus_message_iter_append_fixed_array ui_lazy_dbus()->dbus_message_iter_append_fixed_array
#define dbus_message_iter_close_container ui_lazy_dbus()->dbus_message_iter_close_container
#define dbus_message_iter_get_arg_type ui_lazy_dbus()->dbus_message_iter_get_arg_type
#define dbus_message_iter_get_basic ui_lazy_dbus()->dbus_message_iter_get_basic
#define dbus_message_iter_init ui_lazy_dbus()->dbus_message_iter_init
#define dbus_message_iter_init_append ui_lazy_dbus()->dbus_message_iter_init_append
#define dbus_message_iter_next ui_lazy_dbus()->dbus_message_iter_next
#define dbus_message_iter_open_container ui_lazy_dbus()->dbus_message_iter_open_container
#define dbus_message_iter_recurse ui_lazy_dbus()->dbus_message_iter_recurse
#define dbus_message_new_method_call ui_lazy_dbus()->dbus_message_new_method_call
#define dbus_message_unref ui_lazy_dbus()->dbus_message_unref
#define dbus_threads_init_default ui_lazy_dbus()->dbus_threads_init_default
#endif
#endif
