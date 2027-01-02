// Minimal SDL controller ABI used only by the isolated Linux desktop test.
#include <stdint.h>
#include <stdio.h>

static int state;
static int device;

int SDL_InitSubSystem(uint32_t flags) {
    return flags == 0x2000 ? 0 : -1;
}

void SDL_QuitSubSystem(uint32_t flags) {
    (void)flags;
}

void SDL_GameControllerUpdate(void) {
    FILE *input = fopen("/tmp/session/pad-state", "rb");
    state = input ? fgetc(input) : 0;
    if (input) {
        fclose(input);
    }
}

int SDL_NumJoysticks(void) {
    return state == 'x' ? 0 : 1;
}

void *SDL_GameControllerOpen(int index) {
    return index == 0 ? &device : NULL;
}

void SDL_GameControllerClose(void *handle) {
    (void)handle;
}

int SDL_GameControllerGetAttached(void *handle) {
    return handle == &device && state != 'x';
}

uint8_t SDL_GameControllerGetButton(void *handle, int index) {
    if (handle != &device) {
        return 0;
    }
    return (state == 'a' && index == 0) || (state == 'j' && index == 2)
        || (state == 'e' && index == 10);
}

int16_t SDL_GameControllerGetAxis(void *handle, int index) {
    return handle == &device && index == 0 && state == 'd' ? 28000 : 0;
}
