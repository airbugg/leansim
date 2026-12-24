#import "ObjCText.h"
#import "Texts.h"

#ifdef SAMPLE_FLAG
#define FLAG_TEXT "Objective-C flag is switched on"
#else
#define FLAG_TEXT "Objective-C flag is switched off"
#endif

@implementation ObjCText
+ (NSString *)text { return @"Objective-C text, version 1; " HEADER_TEXT "; " FLAG_TEXT; }
@end
