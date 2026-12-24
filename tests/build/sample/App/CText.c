#include "Texts.h"

#ifdef SAMPLE_FLAG
#define FLAG_TEXT "C flag is switched on"
#else
#define FLAG_TEXT "C flag is switched off"
#endif

const char *c_text(void) { return "C text, version 1; " HEADER_TEXT "; " FLAG_TEXT; }
