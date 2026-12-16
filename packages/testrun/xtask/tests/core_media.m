#import <CoreMedia/CoreMedia.h>

// Force the same data import as native/device_media.m at process startup.
int main(void) {
    return kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms == NULL;
}
