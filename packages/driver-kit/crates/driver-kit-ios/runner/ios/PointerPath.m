#import "ConcreteTap.h"
#import <XCTest/XCTest.h>

// XCTest's own event path. Offsets count from the start of the path.
@protocol SBPointerEvents
- (id)initForTouchAtPoint:(CGPoint)point offset:(double)offset;
- (void)moveToPoint:(CGPoint)point atOffset:(double)offset;
- (void)liftUpAtOffset:(double)offset;
- (id)initForMouseEventsAtLocation:(CGPoint)point;
- (void)moveMouseToPoint:(CGPoint)point atOffset:(double)offset duration:(double)duration;
- (void)dragWithButton:(unsigned long long)button
               toPoint:(CGPoint)point
              atOffset:(double)offset
              duration:(double)duration;
- (void)pressButton:(unsigned long long)button
           atOffset:(double)offset
         clickCount:(unsigned long long)count;
- (void)releaseButton:(unsigned long long)button
             atOffset:(double)offset
           clickCount:(unsigned long long)count;
- (void)scrollWithDeltaVector:(CGVector)delta atOffset:(double)offset duration:(double)duration;
- (void)setModifiers:(unsigned long long)modifiers
    mergeWithCurrentModifierFlags:(BOOL)merge
                         atOffset:(double)offset;
@end

static const double kSettle = 0.05;

static BOOL TouchSupported(Class path) {
    NSString *point = @(@encode(CGPoint));
    return SBHasMethod(path, @selector(initForTouchAtPoint:offset:), "@", @[ point, @"d" ]) &&
           SBHasMethod(path, @selector(moveToPoint:atOffset:), "v", @[ point, @"d" ]) &&
           SBHasMethod(path, @selector(liftUpAtOffset:), "v", @[ @"d" ]);
}
// Checks only what this plan uses, so that one missing method doesn't stop the rest.
static BOOL MouseSupported(Class path, NSDictionary *plan) {
    NSString *point = @(@encode(CGPoint));
    if (!SBHasMethod(path, @selector(initForMouseEventsAtLocation:), "@", @[ point ]) ||
        !SBHasMethod(path, @selector(moveMouseToPoint:atOffset:duration:), "v",
                     @[ point, @"d", @"d" ]))
        return NO;
    NSDictionary *press = plan[@"press"];
    if ([press isKindOfClass:NSDictionary.class] &&
        (!SBHasMethod(path, @selector(pressButton:atOffset:clickCount:), "v",
                      @[ @"Q", @"d", @"Q" ]) ||
         !SBHasMethod(path, @selector(releaseButton:atOffset:clickCount:), "v",
                      @[ @"Q", @"d", @"Q" ]) ||
         ([press[@"modifiers"] unsignedIntegerValue] &&
          !SBHasMethod(path, @selector(setModifiers:mergeWithCurrentModifierFlags:atOffset:), "v",
                       @[ @"Q", @(@encode(BOOL)), @"d" ]))))
        return NO;
    if ([plan[@"drag"] count] &&
        !SBHasMethod(path, @selector(dragWithButton:toPoint:atOffset:duration:), "v",
                     @[ @"Q", point, @"d", @"d" ]))
        return NO;
    return ![plan[@"scroll"] isKindOfClass:NSArray.class] ||
           SBHasMethod(path, @selector(scrollWithDeltaVector:atOffset:duration:), "v",
                       @[ @(@encode(CGVector)), @"d", @"d" ]);
}

static CGPoint At(NSArray<NSNumber *> *step) {
    return CGPointMake(step[1].doubleValue, step[2].doubleValue);
}
static unsigned long long Flags(NSUInteger modifiers) {
    return ((modifiers & 1) ? XCUIKeyModifierShift : 0) |
           ((modifiers & 2) ? XCUIKeyModifierControl : 0) |
           ((modifiers & 4) ? XCUIKeyModifierOption : 0) |
           ((modifiers & 8) ? XCUIKeyModifierCommand : 0);
}

static id TouchPath(Class type, NSDictionary *plan) {
    id<SBPointerEvents> path =
        [(id<SBPointerEvents>)[type alloc] initForTouchAtPoint:At([plan[@"travel"] lastObject])
                                                        offset:0];
    double end = 0;
    for (NSArray<NSNumber *> *step in plan[@"drag"]) {
        end = step[0].doubleValue;
        [path moveToPoint:At(step) atOffset:end];
    }
    // A swipe that takes no time still needs a moment before the finger lifts.
    [path liftUpAtOffset:MAX(end, kSettle)];
    return path;
}

// Each movement has to begin exactly where the one before ended and last longer than
// a millisecond, or XCTest raises an exception. Returns when the last one ends.
static double Follow(NSArray<NSArray<NSNumber *> *> *steps, double start,
                     void (^move)(CGPoint to, double at, double duration)) {
    double now = start;
    for (NSArray<NSNumber *> *step in steps) {
        double duration = MAX(start + step[0].doubleValue - now, 0.01);
        move(At(step), now, duration);
        now += duration;
    }
    return now;
}

static id MousePath(Class type, NSDictionary *plan) {
    NSArray *travel = plan[@"travel"], *drag = plan[@"drag"];
    id<SBPointerEvents> path =
        [(id<SBPointerEvents>)[type alloc] initForMouseEventsAtLocation:At(travel.firstObject)];
    // Without a first movement, apps receive none of the events that follow.
    double now = Follow(travel, 0, ^(CGPoint to, double at, double duration) {
        [path moveMouseToPoint:to atOffset:at duration:duration];
    });
    now += kSettle;
    NSDictionary *press = plan[@"press"];
    if ([press isKindOfClass:NSDictionary.class]) {
        // XCTest counts the buttons from one.
        unsigned long long button =
            1 + [@[ @"left", @"right", @"middle" ] indexOfObject:press[@"button"]];
        unsigned long long flags = Flags([press[@"modifiers"] unsignedIntegerValue]);
        if (flags) [path setModifiers:flags mergeWithCurrentModifierFlags:NO atOffset:now - 0.02];
        for (unsigned long long count = 1; count <= [press[@"count"] unsignedLongLongValue];
             ++count) {
            [path pressButton:button atOffset:now clickCount:count];
            now = Follow(drag, now, ^(CGPoint to, double at, double duration) {
                [path dragWithButton:button toPoint:to atOffset:at duration:duration];
            });
            now += drag.count ? 0.02 : kSettle;
            [path releaseButton:button atOffset:now clickCount:count];
            now += kSettle;
        }
        if (flags) [path setModifiers:0 mergeWithCurrentModifierFlags:NO atOffset:now];
    }
    NSArray<NSNumber *> *scroll = plan[@"scroll"];
    if ([scroll isKindOfClass:NSArray.class])
        [path scrollWithDeltaVector:CGVectorMake(scroll[0].doubleValue, scroll[1].doubleValue)
                           atOffset:now
                           duration:0.2];
    return path;
}

id SBPointerPath(NSDictionary *plan, NSError **error) {
    NSString *message = @"XCTest's pointer events are unavailable or incompatible";
    @try {
        Class type = NSClassFromString(@"XCPointerEventPath");
        BOOL mouse = [plan[@"tool"] isEqual:@"mouse"];
        if (type && (mouse ? MouseSupported(type, plan) : TouchSupported(type)))
            return mouse ? MousePath(type, plan) : TouchPath(type, plan);
    } @catch (NSException *exception) {
        message = @"Preparing the pointer events raised an exception";
    }
    *error = [NSError errorWithDomain:@"TestrunPointerPath"
                                 code:1
                             userInfo:@{NSLocalizedDescriptionKey : message}];
    return nil;
}
