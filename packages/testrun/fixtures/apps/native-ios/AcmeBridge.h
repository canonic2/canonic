#import "../../shared/diagnostics/apple/AcmeObjCFaults.h"
#include <stdbool.h>
void acme_native_crash(bool corrected);
void acme_native_hang(bool corrected);
int acme_native_retain(bool corrected);
