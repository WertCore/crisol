//! The typed-array protocol pieces that sit on top of the byte store (D-415): the constructors'
//! argument dispatch and `new.target` handling, `TypedArraySpeciesCreate` and
//! `TypedArrayCreateFromConstructor`, `%TypedArray%.from`/`of` through their receiver, and the
//! `%TypedArray%.prototype` methods that used to be `Array.prototype`'s, aliased.
//!
//! A child module of the crate root so it reaches the root's private helpers through `super`.

use super::*;

/// The element kind of `value` when it is one of the current realm's intrinsic typed-array
/// constructors — read from the built-in index in its internal slot, so a program that assigns
/// over `Int8Array.prototype.constructor` or the global cannot make something else answer.
pub(super) fn intrinsic_typed_kind(value: u64) -> Option<ElementKind> {
    if Value::from_bits(value).kind() != crisol_value::Kind::Object {
        return None;
    }
    let handle = handle_of(value)?;
    let encoded = with_runtime(|runtime| {
        runtime
            .heap
            .internal(handle, 0)
            .and_then(|slot| slot.as_number())
    })?;
    if encoded >= 0.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked negative, and the count of built-ins is tiny"
    )]
    let native = (-encoded - 1.0) as usize;
    let (name, _) = GLOBAL_NATIVES.get(native.checked_sub(NATIVES.len())?)?;
    let tag = TYPED_ARRAY_NAMES.iter().position(|each| each == name)?;
    if multi_realm() && callee_realm(value) != Some(current_realm()) {
        return None;
    }
    ElementKind::from_tag(tag)
}

/// `SpeciesConstructor(exemplar, defaultConstructor)` for a typed array: `None` when the result
/// is (or behaves exactly as) an intrinsic constructor, in which case the kind to build is given,
/// and `Some(constructor)` for anything a program supplied.
fn typed_species(exemplar: u64, default: ElementKind) -> Result<Result<ElementKind, u64>, u64> {
    let constructor = with_rooted(&[exemplar], || property_of(exemplar, "constructor"));
    if Value::from_bits(constructor).is_exception() {
        return Err(constructor);
    }
    if Value::from_bits(constructor).is_undefined() {
        return Ok(Ok(default));
    }
    if Value::from_bits(constructor).kind() != crisol_value::Kind::Object {
        return Err(raise("the constructor is not an object", "TypeError"));
    }
    let Some(symbol) = well_known_symbol("species") else {
        return Ok(Ok(default));
    };
    let species = with_rooted(&[exemplar, constructor], || {
        crisol_computed_load(constructor, symbol)
    });
    if Value::from_bits(species).is_exception() {
        return Err(species);
    }
    if Value::from_bits(species).is_nullish() {
        return Ok(Ok(default));
    }
    if !is_constructor(species) {
        return Err(raise("the species is not a constructor", "TypeError"));
    }
    Ok(intrinsic_typed_kind(species).ok_or(species))
}

/// `TypedArrayCreateFromConstructor(constructor, arguments)`: constructs, then checks the result
/// is a typed array in bounds and — for a single length argument — at least that long.
pub(super) fn typed_create_from_constructor(constructor: u64, args: &[u64]) -> Result<u64, u64> {
    if let ([only], Some(kind)) = (args, intrinsic_typed_kind(constructor))
        && let Some(length) = Value::from_bits(*only).as_number()
    {
        // The intrinsic constructor over a length is unobservable: build it directly.
        return typed_array_over_new_buffer(kind, count_of(length));
    }
    let mut slots = args.to_vec();
    if slots.is_empty() {
        slots.push(Value::UNDEFINED.to_bits());
    }
    let made = with_rooted(args, || {
        // SAFETY: `slots` holds at least `args.len()` readable values and outlives the call.
        unsafe { construct_with(constructor, constructor, args.len() as u64, slots.as_ptr()) }
    });
    if Value::from_bits(made).is_exception() {
        return Err(made);
    }
    let (buffer, _, length, _) = validate_typed_array(made)?;
    if let [only] = args
        && let Some(wanted) = Value::from_bits(*only).as_number()
    {
        // A length argument means the caller writes the result (`from`, `of`, `map`, `filter`,
        // `slice`): `ValidateTypedArray(newObj, ~write~)` refuses an immutable buffer (D-422).
        if is_immutable_buffer(buffer) {
            return Err(raise(
                "the constructed typed array's buffer is immutable",
                "TypeError",
            ));
        }
        if index_number(length) < wanted {
            return Err(raise(
                "the constructed typed array is too short",
                "TypeError",
            ));
        }
    }
    Ok(made)
}

/// `TypedArraySpeciesCreate(exemplar, arguments)`. The common case — no `constructor` override
/// and an intrinsic species — builds directly with a length; anything else is constructed.
fn typed_species_create(exemplar: u64, kind: ElementKind, args: &[u64]) -> Result<u64, u64> {
    let species = with_rooted(args, || typed_species(exemplar, kind))?;
    let made = match species {
        Ok(built) => {
            if let [only] = args
                && let Some(length) = Value::from_bits(*only).as_number()
            {
                typed_array_over_new_buffer(built, count_of(length))?
            } else {
                // `subarray`'s (buffer, offset, length?) over the intrinsic of the species kind.
                let mut slots = args.to_vec();
                slots.resize(3, Value::UNDEFINED.to_bits());
                let buffer = slots[0];
                // SAFETY: `slots` holds three readable values and outlives the call.
                let made =
                    unsafe { typed_array_over_buffer_into(None, built, buffer, 3, slots.as_ptr()) };
                if Value::from_bits(made).is_exception() {
                    return Err(made);
                }
                made
            }
        }
        Err(constructor) => with_rooted(&[exemplar], || {
            typed_create_from_constructor(constructor, args)
        })?,
    };
    let (.., made_kind) = typed_array_parts(made)
        .ok_or_else(|| raise("the species did not build a typed array", "TypeError"))?;
    if made_kind.is_bigint() != kind.is_bigint() {
        return Err(raise(
            "the species built a typed array of another content type",
            "TypeError",
        ));
    }
    Ok(made)
}

/// Whether iterating `source` through `method` is exactly a walk over its elements: a real
/// array, the intrinsic `%Array.prototype.values%`, and the array iterator's own `next` — so the
/// constructor may read the elements directly instead of allocating an iterator.
fn pristine_array_iteration(source: u64, method: u64) -> bool {
    if elements_of(source).is_none() || proxy_parts(source).is_some() {
        return false;
    }
    let intrinsic = ARRAY_VALUES_INTRINSIC.with(std::cell::Cell::get);
    if intrinsic.map(|values| values.to_value().to_bits()) != Some(method) {
        return false;
    }
    let Some(prototype) = ARRAY_ITERATOR_PROTOTYPE.with(std::cell::Cell::get) else {
        return false;
    };
    let next = property_of(prototype.to_value().to_bits(), "next");
    let native: Native = array_iterator_next;
    is_callable(next) && std::ptr::eq(closure_code(next), native as *const u8)
}

/// `GetMethod(value, @@iterator)`: `None` for `undefined`/`null`, the `TypeError` for anything
/// else that is not callable.
fn iterator_method(value: u64) -> Result<Option<u64>, u64> {
    let Some(key) = iterator_key() else {
        return Ok(None);
    };
    let method = with_rooted(&[value], || symbol_property_load(value, &key));
    if Value::from_bits(method).is_exception() {
        return Err(method);
    }
    if Value::from_bits(method).is_nullish() {
        return Ok(None);
    }
    if !is_callable(method) {
        return Err(raise("Symbol.iterator is not a function", "TypeError"));
    }
    Ok(Some(method))
}

/// `IteratorToList(GetIteratorFromMethod(value, method))` as an array, unrooted. `next` is read
/// once, when the iterator is got, and that function steps it to the end (D-422).
fn iterate_with(value: u64, method: u64) -> u64 {
    with_rooted(&[value, method], || {
        let iterator = call_value(method, value, &[]);
        if Value::from_bits(iterator).is_exception() {
            return iterator;
        }
        if Value::from_bits(iterator).kind() != crisol_value::Kind::Object {
            return raise("the iterator is not an object", "TypeError");
        }
        with_rooted(&[iterator], || {
            let next = property_of(iterator, "next");
            if Value::from_bits(next).is_exception() {
                return next;
            }
            let list = array_of_values(&[]);
            let Some(held) = handle_of(list) else {
                return list;
            };
            with_rooted(&[next, list], || {
                let mut count = 0usize;
                loop {
                    match iterator_step_value(iterator, next) {
                        Err(thrown) => return thrown,
                        Ok(None) => return list,
                        Ok(Some(item)) => {
                            if count > MAX_BYTE_LENGTH {
                                return raise("this iterator does not end", "RangeError");
                            }
                            with_rooted(&[item], || {
                                with_runtime(|runtime| {
                                    runtime
                                        .heap
                                        .set_element(held, count, Value::from_bits(item));
                                });
                            });
                            count += 1;
                        }
                    }
                }
            })
        })
    })
}

/// The typed-array constructor body shared by all eleven kinds: `new.target` required, the
/// receiver `new` allocated from `new.target.prototype` initialised in place, and the first
/// argument dispatched as the specification does — a typed array, a buffer, an iterable, an
/// array-like, or a length.
///
/// # Safety
///
/// `argv` must point to `argc` readable values.
pub(super) unsafe fn construct_typed_array(
    kind: ElementKind,
    closure: u64,
    this_value: u64,
    new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if Value::from_bits(new_target).is_undefined() {
        return raise(
            &format!("Constructor {} requires 'new'", kind.ctor_name()),
            "TypeError",
        );
    }
    let target = constructed_receiver(this_value, new_target, TYPED_ARRAY_BRAND);
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let first = unsafe { argument(argc, argv, 0) };
    // SAFETY: as above.
    let mut live = unsafe { live_values(this_value, argc, argv) };
    live.extend([closure, new_target]);
    with_rooted(&live, || {
        if argc == 0 || Value::from_bits(first).kind() != crisol_value::Kind::Object {
            let length = if argc == 0 {
                0
            } else {
                match to_index(first) {
                    Ok(length) => length,
                    Err(thrown) => return thrown,
                }
            };
            // `AllocateTypedArray` reads the prototype after `ToIndex` (D-422).
            if let Err(thrown) = link_receiver_prototype(closure, target, new_target) {
                return thrown;
            }
            return settle(typed_array_over_new_buffer_into(target, kind, length));
        }
        if let Err(thrown) = link_receiver_prototype(closure, target, new_target) {
            return thrown;
        }
        if is_typed_array(first) {
            return settle(typed_array_from_typed_array(target, kind, first));
        }
        if is_buffer(first) {
            // SAFETY: as above.
            return unsafe { typed_array_over_buffer_into(target, kind, first, argc, argv) };
        }
        let method = match iterator_method(first) {
            Ok(method) => method,
            Err(thrown) => return thrown,
        };
        match method {
            Some(method) if !pristine_array_iteration(first, method) => {
                let values = iterate_with(first, method);
                if Value::from_bits(values).is_exception() {
                    return values;
                }
                with_rooted(&[values], || {
                    typed_array_from_elements_into(target, kind, values)
                })
            }
            // `IteratorToList` first, then the conversions: a `valueOf` that changes the source
            // array does not change what was iterated, so the elements are copied out first.
            Some(_) => {
                let values = elements_of(first).map_or_else(Vec::new, |(array, length)| {
                    (0..length).map(|index| element_at(array, index)).collect()
                });
                let copy = array_of_values(&values);
                with_rooted(&[copy], || {
                    typed_array_from_elements_into(target, kind, copy)
                })
            }
            None => typed_array_from_elements_into(target, kind, first),
        }
    })
}

/// `InitializeTypedArrayFromTypedArray`: a fresh buffer holding `source`'s elements converted to
/// `kind` — a byte copy when the kinds match.
fn typed_array_from_typed_array(
    target: Option<u64>,
    kind: ElementKind,
    source: u64,
) -> Result<u64, u64> {
    let (source_buffer, source_offset, length, source_kind) = validate_typed_array(source)?;
    if source_kind.is_bigint() != kind.is_bigint() {
        return Err(raise(
            "cannot mix BigInt and other types, use explicit conversions",
            "TypeError",
        ));
    }
    let result = typed_array_over_new_buffer_into(target, kind, length)?;
    if source_kind == kind {
        let bytes = handle_of(source_buffer).and_then(|from| {
            with_runtime(|runtime| {
                runtime
                    .heap
                    .read_bytes(from, source_offset, length * kind.bytes())
            })
        });
        if let (Some(bytes), Some((buffer, offset, ..))) = (bytes, typed_array_parts(result))
            && let Some(into) = handle_of(buffer)
        {
            with_runtime(|runtime| runtime.heap.write_bytes(into, offset, &bytes));
        }
        return Ok(result);
    }
    with_rooted(&[result, source], || {
        for index in 0..length {
            let element = typed_array_element_load(source, index);
            if let Some(thrown) = typed_array_element_store(result, index, element) {
                return Err(thrown);
            }
        }
        Ok(result)
    })
}

// ------------------------------ %TypedArray%.from / of ------------------------------

/// `%TypedArray%.from(source, mapfn, thisArg)` — through the receiver as a constructor.
pub(super) extern "C" fn typed_array_from(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if !is_constructor(this_value) {
        return raise("TypedArray.from: this is not a constructor", "TypeError");
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (source, mapper, this_arg) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    let mapping = !Value::from_bits(mapper).is_undefined();
    if mapping && !is_callable(mapper) {
        return raise(
            "TypedArray.from: the map function is not callable",
            "TypeError",
        );
    }
    // SAFETY: as above.
    let live = unsafe { live_values(this_value, argc, argv) };
    settle(with_rooted(&live, || {
        let method = iterator_method(source)?;
        let list = match method {
            Some(method) => {
                let values = iterate_with(source, method);
                if Value::from_bits(values).is_exception() {
                    return Err(values);
                }
                Some(values)
            }
            None => {
                if Value::from_bits(source).is_nullish() {
                    return Err(raise(
                        "cannot convert undefined or null to object",
                        "TypeError",
                    ));
                }
                None
            }
        };
        let array_like = list.unwrap_or(source);
        with_rooted(&[array_like], || {
            let length = match list {
                Some(values) => elements_of(values).map_or(0, |(_, length)| length),
                None => walk_length(array_like)?,
            };
            let target = typed_create_from_constructor(this_value, &[index_value(length)])?;
            with_rooted(&[target], || {
                for index in 0..length {
                    let value = indexed_get_checked(array_like, index)?;
                    let stored = if mapping {
                        let mapped = with_rooted(&[value], || {
                            call_value(mapper, this_arg, &[value, index_value(index)])
                        });
                        if Value::from_bits(mapped).is_exception() {
                            return Err(mapped);
                        }
                        mapped
                    } else {
                        value
                    };
                    set_typed_or_generic(target, index, stored)?;
                }
                Ok(target)
            })
        })
    }))
}

/// `Set(target, index, value, true)` on what `TypedArrayCreateFromConstructor` validated as a
/// typed array: its integer-indexed `[[Set]]`, which coerces and ignores an index now out of range.
fn set_typed_or_generic(target: u64, index: usize, value: u64) -> Result<(), u64> {
    match typed_array_element_store(target, index, value) {
        Some(thrown) => Err(thrown),
        None => Ok(()),
    }
}

/// `%TypedArray%.of(...items)` — through the receiver as a constructor.
pub(super) extern "C" fn typed_array_of(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if !is_constructor(this_value) {
        return raise("TypedArray.of: this is not a constructor", "TypeError");
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let live = unsafe { live_values(this_value, argc, argv) };
    settle(with_rooted(&live, || {
        let count = argc as usize;
        let target = typed_create_from_constructor(this_value, &[index_value(count)])?;
        with_rooted(&[target], || {
            for (index, item) in live.iter().skip(1).enumerate() {
                set_typed_or_generic(target, index, *item)?;
            }
            Ok(target)
        })
    }))
}

// ------------------------------ prototype methods ------------------------------

/// The receiver validated and its current length — `ValidateTypedArray` then `TypedArrayLength`.
pub(super) fn receiver(this_value: u64) -> Result<(usize, ElementKind), u64> {
    validate_typed_array(this_value).map(|(_, _, length, kind)| (length, kind))
}

/// [`receiver`] for a method that writes it: a view over an immutable buffer is a `TypeError`
/// before any argument is read (D-422).
fn write_receiver(this_value: u64) -> Result<(usize, ElementKind), u64> {
    validate_typed_array_for_write(this_value).map(|(_, _, length, kind)| (length, kind))
}

/// `IsValidIntegerIndex(O, index)` as it stands now.
fn has_index(object: u64, index: usize) -> bool {
    typed_array_parts(object).is_some_and(|(_, _, length, _)| index < length)
}

/// `ToIntegerOrInfinity(value)` resolved against `length` as a relative start, the way `at`,
/// `includes`, `indexOf` and `with` read it — still signed and unclamped.
fn integer_argument(value: u64) -> Result<f64, u64> {
    if Value::from_bits(value).is_undefined() {
        return Ok(0.0);
    }
    integer_or_infinity(value)
}

/// `%TypedArray%.prototype.at(index)`.
pub(super) extern "C" fn typed_array_at(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let requested = unsafe { argument(argc, argv, 0) };
    let relative = match with_rooted(&[this_value], || integer_argument(requested)) {
        Ok(relative) => relative,
        Err(thrown) => return thrown,
    };
    let span = index_number(length);
    let index = if relative >= 0.0 {
        relative
    } else {
        span + relative
    };
    if index < 0.0 || index >= span {
        return Value::UNDEFINED.to_bits();
    }
    typed_array_element_load(this_value, count_of(index))
}

/// The search, iteration and predicate methods, which share one walk: `every`, `some`, `find`,
/// `findIndex`, `findLast`, `findLastIndex` and `forEach`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Walk {
    Every,
    Some,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    ForEach,
}

/// The shared body of the [`Walk`] methods.
///
/// # Safety
///
/// `argv` must point to `argc` readable values.
unsafe fn typed_walk(this_value: u64, argc: u64, argv: *const u64, walk: Walk) -> u64 {
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let (callback, this_arg) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    if !is_callable(callback) {
        return raise("a callback must be a function", "TypeError");
    }
    let backwards = matches!(walk, Walk::FindLast | Walk::FindLastIndex);
    with_rooted(&[this_value, callback, this_arg], || {
        for step in 0..length {
            let index = if backwards { length - 1 - step } else { step };
            let element = typed_array_element_load(this_value, index);
            let verdict = with_rooted(&[element], || {
                call_value(
                    callback,
                    this_arg,
                    &[element, index_value(index), this_value],
                )
            });
            if Value::from_bits(verdict).is_exception() {
                return verdict;
            }
            let truthy = is_truthy(Value::from_bits(verdict));
            match walk {
                Walk::Every if !truthy => return Value::FALSE.to_bits(),
                Walk::Some if truthy => return Value::TRUE.to_bits(),
                Walk::Find | Walk::FindLast if truthy => return element,
                Walk::FindIndex | Walk::FindLastIndex if truthy => return index_value(index),
                _ => {}
            }
        }
        match walk {
            Walk::Every => Value::TRUE.to_bits(),
            Walk::Some => Value::FALSE.to_bits(),
            Walk::FindIndex | Walk::FindLastIndex => Value::number(-1.0).to_bits(),
            Walk::Find | Walk::FindLast | Walk::ForEach => Value::UNDEFINED.to_bits(),
        }
    })
}

macro_rules! typed_walk_method {
    ($name:ident, $walk:expr) => {
        pub(super) extern "C" fn $name(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            unsafe { typed_walk(this_value, argc, argv, $walk) }
        }
    };
}

typed_walk_method!(typed_array_every, Walk::Every);
typed_walk_method!(typed_array_some, Walk::Some);
typed_walk_method!(typed_array_find, Walk::Find);
typed_walk_method!(typed_array_find_index, Walk::FindIndex);
typed_walk_method!(typed_array_find_last, Walk::FindLast);
typed_walk_method!(typed_array_find_last_index, Walk::FindLastIndex);
typed_walk_method!(typed_array_for_each, Walk::ForEach);

/// `reduce` and `reduceRight`.
///
/// # Safety
///
/// `argv` must point to `argc` readable values.
unsafe fn typed_reduce(this_value: u64, argc: u64, argv: *const u64, backwards: bool) -> u64 {
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let callback = unsafe { argument(argc, argv, 0) };
    if !is_callable(callback) {
        return raise("a callback must be a function", "TypeError");
    }
    if length == 0 && argc < 2 {
        return raise(
            "reduce of an empty typed array with no initial value",
            "TypeError",
        );
    }
    let mut steps = (0..length).map(|step| if backwards { length - 1 - step } else { step });
    let mut total = if argc >= 2 {
        // SAFETY: as above.
        unsafe { argument(argc, argv, 1) }
    } else {
        steps.next().map_or(Value::UNDEFINED.to_bits(), |first| {
            typed_array_element_load(this_value, first)
        })
    };
    with_rooted(&[this_value, callback], || {
        for index in steps {
            let element = typed_array_element_load(this_value, index);
            total = with_rooted(&[total, element], || {
                call_value(
                    callback,
                    Value::UNDEFINED.to_bits(),
                    &[total, element, index_value(index), this_value],
                )
            });
            if Value::from_bits(total).is_exception() {
                return total;
            }
        }
        total
    })
}

pub(super) extern "C" fn typed_array_reduce(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    unsafe { typed_reduce(this_value, argc, argv, false) }
}

pub(super) extern "C" fn typed_array_reduce_right(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    unsafe { typed_reduce(this_value, argc, argv, true) }
}

/// `includes`, `indexOf` and `lastIndexOf`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Search {
    Includes,
    IndexOf,
    LastIndexOf,
}

/// # Safety
///
/// `argv` must point to `argc` readable values.
unsafe fn typed_search(this_value: u64, argc: u64, argv: *const u64, search: Search) -> u64 {
    let not_found = || {
        if search == Search::Includes {
            Value::FALSE.to_bits()
        } else {
            Value::number(-1.0).to_bits()
        }
    };
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    if length == 0 {
        return not_found();
    }
    // SAFETY: the caller promises `argc` readable values at `argv`.
    let (wanted, from) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    let span = index_number(length);
    let start = if search == Search::LastIndexOf && argc < 2 {
        span - 1.0
    } else {
        match with_rooted(&[this_value, wanted], || integer_argument(from)) {
            Ok(start) => start,
            Err(thrown) => return thrown,
        }
    };
    let found = |index: usize| {
        if search == Search::Includes {
            let element = typed_array_element_load(this_value, index);
            // A BigInt element is a fresh heap value: compared by value, not identity.
            if Value::from_bits(element).is_bigint() {
                strict_equal_bool(element, wanted)
            } else {
                same_value_zero(element, wanted)
            }
        } else {
            // `HasProperty` first: an index the buffer no longer covers is skipped, not compared.
            has_index(this_value, index)
                && strict_equal_bool(typed_array_element_load(this_value, index), wanted)
        }
    };
    with_rooted(&[this_value, wanted], || {
        if search == Search::LastIndexOf {
            if start == f64::NEG_INFINITY {
                return not_found();
            }
            let first = if start >= 0.0 {
                start.min(span - 1.0)
            } else {
                span + start
            };
            if first < 0.0 {
                return not_found();
            }
            for index in (0..=count_of(first)).rev() {
                if found(index) {
                    return index_value(index);
                }
            }
            return not_found();
        }
        if start == f64::INFINITY {
            return not_found();
        }
        let first = if start >= 0.0 {
            start
        } else {
            (span + start).max(0.0)
        };
        for index in count_of(first)..length {
            if found(index) {
                return if search == Search::Includes {
                    Value::TRUE.to_bits()
                } else {
                    index_value(index)
                };
            }
        }
        not_found()
    })
}

macro_rules! typed_search_method {
    ($name:ident, $search:expr) => {
        pub(super) extern "C" fn $name(
            _closure: u64,
            this_value: u64,
            _new_target: u64,
            argc: u64,
            argv: *const u64,
        ) -> u64 {
            // SAFETY: the convention guarantees `argc` readable values at `argv`.
            unsafe { typed_search(this_value, argc, argv, $search) }
        }
    };
}

typed_search_method!(typed_array_includes, Search::Includes);
typed_search_method!(typed_array_index_of, Search::IndexOf);
typed_search_method!(typed_array_last_index_of, Search::LastIndexOf);

/// `%TypedArray%.prototype.join(separator)`.
pub(super) extern "C" fn typed_array_join(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let separator = unsafe { argument(argc, argv, 0) };
    settle(with_rooted(&[this_value], || {
        let separator = if Value::from_bits(separator).is_undefined() {
            Contents::Text(",".to_owned())
        } else {
            argument_contents(separator)?
        };
        // The separator's `toString` may have detached or shrunk the buffer: every index past the
        // current length reads `undefined`, which joins as the empty string.
        Ok(join_elements(this_value, length, &separator, false)?.into_value())
    }))
}

/// `%TypedArray%.prototype.toLocaleString()`.
pub(super) extern "C" fn typed_array_to_locale_string(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    let (length, _) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    settle(with_rooted(&[this_value], || {
        Ok(join_elements(this_value, length, &Contents::Text(",".to_owned()), true)?.into_value())
    }))
}

/// `keys`, `values` and `entries`: validated, then the ordinary array iterator.
fn typed_iterator(this_value: u64, kind: f64) -> u64 {
    if let Err(thrown) = receiver(this_value) {
        return thrown;
    }
    new_array_iterator(this_value, kind)
}

pub(super) extern "C" fn typed_array_keys(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    typed_iterator(this_value, 0.0)
}

pub(super) extern "C" fn typed_array_values(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    typed_iterator(this_value, 1.0)
}

pub(super) extern "C" fn typed_array_entries(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    typed_iterator(this_value, 2.0)
}

/// Reads a typed array's whole viewed byte range — `offset..offset + length * size`.
fn view_bytes(object: u64) -> Option<(GcRef, usize, Vec<u8>, ElementKind)> {
    let (buffer, offset, length, kind) = typed_array_parts(object)?;
    let handle = handle_of(buffer)?;
    let bytes = with_runtime(|runtime| {
        runtime
            .heap
            .read_bytes(handle, offset, length * kind.bytes())
    })?;
    Some((handle, offset, bytes, kind))
}

/// `%TypedArray%.prototype.reverse()` — in place, by element, with no user code in between.
pub(super) extern "C" fn typed_array_reverse(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    _argc: u64,
    _argv: *const u64,
) -> u64 {
    if let Err(thrown) = write_receiver(this_value) {
        return thrown;
    }
    if let Some((handle, offset, mut bytes, kind)) = view_bytes(this_value) {
        let size = kind.bytes();
        let count = bytes.len() / size;
        for index in 0..count / 2 {
            let other = count - 1 - index;
            for byte in 0..size {
                bytes.swap(index * size + byte, other * size + byte);
            }
        }
        with_runtime(|runtime| runtime.heap.write_bytes(handle, offset, &bytes));
    }
    this_value
}

/// `%TypedArray%.prototype.fill(value, start, end)`.
pub(super) extern "C" fn typed_array_fill(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, kind) = match write_receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (value, start, end) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    settle(with_rooted(&[this_value, start, end], || {
        // The value is coerced once, before the bounds, as the specification orders it.
        let coerced = if kind.is_bigint() {
            let big = to_bigint(value);
            if Value::from_bits(big).is_exception() {
                return Err(big);
            }
            big
        } else {
            Value::number(coerce_number_strict(value)?).to_bits()
        };
        with_rooted(&[coerced], || {
            let first = relative_index(start, length, 0)?;
            let last = relative_index(end, length, length)?;
            // The coercions can detach or shrink the buffer.
            let (_, _, now, _) = validate_typed_array(this_value)?;
            let last = last.min(now);
            let Some((buffer, offset, _, _)) = typed_array_parts(this_value) else {
                return Ok(this_value);
            };
            if first < last
                && let Some(handle) = handle_of(buffer)
            {
                let encoded = match bigint_of(coerced) {
                    Some(big) if kind.is_bigint() => kind.bigint_to_bytes(&big),
                    _ => kind.to_bytes(Value::from_bits(coerced).as_number().unwrap_or(0.0)),
                };
                let size = kind.bytes();
                let mut run = Vec::with_capacity((last - first) * size);
                for _ in first..last {
                    run.extend_from_slice(&encoded[..size]);
                }
                with_runtime(|runtime| {
                    runtime
                        .heap
                        .write_bytes(handle, offset + first * size, &run);
                });
            }
            Ok(this_value)
        })
    }))
}

/// `%TypedArray%.prototype.copyWithin(target, start, end)`.
pub(super) extern "C" fn typed_array_copy_within(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, _) = match write_receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (to, start, end) = unsafe {
        (
            argument(argc, argv, 0),
            argument(argc, argv, 1),
            argument(argc, argv, 2),
        )
    };
    settle(with_rooted(&[this_value, start, end], || {
        let to = relative_index(to, length, 0)?;
        let from = relative_index(start, length, 0)?;
        let last = relative_index(end, length, length)?;
        let count = last.saturating_sub(from).min(length.saturating_sub(to));
        if count == 0 {
            return Ok(this_value);
        }
        let (buffer, offset, now, kind) = validate_typed_array(this_value)?;
        let size = kind.bytes();
        let limit = offset + now * size;
        let Some(handle) = handle_of(buffer) else {
            return Ok(this_value);
        };
        let mut to_byte = to * size + offset;
        let mut from_byte = from * size + offset;
        // A coercion that shrank the buffer clamps the copy to the bytes both ends still have,
        // before the direction is chosen.
        let mut remaining = (count * size)
            .min(limit.saturating_sub(from_byte))
            .min(limit.saturating_sub(to_byte));
        let Some(mut bytes) = with_runtime(|runtime| runtime.heap.read_bytes(handle, 0, limit))
        else {
            return Ok(this_value);
        };
        if from_byte < to_byte && to_byte < from_byte + remaining {
            // Backwards, from the last byte, so an overlapping run is not overwritten early.
            from_byte += remaining - 1;
            to_byte += remaining - 1;
            while remaining > 0 && from_byte < limit && to_byte < limit {
                bytes[to_byte] = bytes[from_byte];
                remaining -= 1;
                if remaining > 0 {
                    from_byte -= 1;
                    to_byte -= 1;
                }
            }
        } else {
            while remaining > 0 && from_byte < limit && to_byte < limit {
                bytes[to_byte] = bytes[from_byte];
                from_byte += 1;
                to_byte += 1;
                remaining -= 1;
            }
        }
        with_runtime(|runtime| runtime.heap.write_bytes(handle, 0, &bytes));
        Ok(this_value)
    }))
}

/// `%TypedArray%.prototype.slice(start, end)` through `TypedArraySpeciesCreate`.
pub(super) extern "C" fn typed_array_slice(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, kind) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (start, end) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, end], || {
        let first = relative_index(start, length, 0)?;
        let last = relative_index(end, length, length)?;
        let count = last.saturating_sub(first);
        let result = typed_species_create(this_value, kind, &[index_value(count)])?;
        if count == 0 {
            return Ok(result);
        }
        with_rooted(&[result], || {
            let (buffer, offset, now, _) = validate_typed_array(this_value)?;
            let last = last.min(now);
            let count = last.saturating_sub(first);
            let Some((target_buffer, target_offset, _, target_kind)) = typed_array_parts(result)
            else {
                return Ok(result);
            };
            if target_kind == kind {
                // Same type: a byte copy, bounded by both views as they are now — one byte at a
                // time, in order, as the specification has it, which is observable when a species
                // answered a view over the same buffer.
                let size = kind.bytes();
                let (target_length, _) = receiver(result).unwrap_or((0, kind));
                let bytes_wanted = count.min(target_length) * size;
                if let (Some(from), Some(into)) = (handle_of(buffer), handle_of(target_buffer)) {
                    if from == into {
                        let total = buffer_byte_length(buffer);
                        if let Some(mut bytes) =
                            with_runtime(|runtime| runtime.heap.read_bytes(from, 0, total))
                        {
                            let source = offset + first * size;
                            for step in 0..bytes_wanted {
                                if source + step < total && target_offset + step < total {
                                    bytes[target_offset + step] = bytes[source + step];
                                }
                            }
                            with_runtime(|runtime| runtime.heap.write_bytes(from, 0, &bytes));
                        }
                    } else if let Some(bytes) = with_runtime(|runtime| {
                        runtime
                            .heap
                            .read_bytes(from, offset + first * size, bytes_wanted)
                    }) {
                        with_runtime(|runtime| {
                            runtime.heap.write_bytes(into, target_offset, &bytes);
                        });
                    }
                }
                return Ok(result);
            }
            for (position, index) in (first..last).enumerate() {
                let element = typed_array_element_load(this_value, index);
                set_typed_or_generic(result, position, element)?;
            }
            Ok(result)
        })
    }))
}

/// `%TypedArray%.prototype.subarray(start, end)` through `TypedArraySpeciesCreate`.
pub(super) extern "C" fn typed_array_subarray(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    // Not `ValidateTypedArray`: a detached or out-of-bounds receiver is allowed here, and reads a
    // length of zero.
    let Some((buffer, byte_offset, length, kind)) =
        typed_array_parts(this_value).filter(|_| is_typed_array(this_value))
    else {
        return raise("this is not a typed array", "TypeError");
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (start, end) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    let stored_offset = property_number(this_value, TA_OFFSET).map_or(byte_offset, count_of);
    settle(with_rooted(&[this_value, buffer, end], || {
        let first = relative_index(start, length, 0)?;
        let begin_byte = index_value(stored_offset + first * kind.bytes());
        if typed_array_tracks_length(this_value) && Value::from_bits(end).is_undefined() {
            return typed_species_create(this_value, kind, &[buffer, begin_byte]);
        }
        let last = relative_index(end, length, length)?;
        let count = last.saturating_sub(first);
        typed_species_create(this_value, kind, &[buffer, begin_byte, index_value(count)])
    }))
}

/// `%TypedArray%.prototype.map(callback, thisArg)`.
pub(super) extern "C" fn typed_array_map(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, kind) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (callback, this_arg) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    if !is_callable(callback) {
        return raise("a callback must be a function", "TypeError");
    }
    settle(with_rooted(&[this_value, callback, this_arg], || {
        let result = typed_species_create(this_value, kind, &[index_value(length)])?;
        with_rooted(&[result], || {
            for index in 0..length {
                let element = typed_array_element_load(this_value, index);
                let mapped = with_rooted(&[element], || {
                    call_value(
                        callback,
                        this_arg,
                        &[element, index_value(index), this_value],
                    )
                });
                if Value::from_bits(mapped).is_exception() {
                    return Err(mapped);
                }
                set_typed_or_generic(result, index, mapped)?;
            }
            Ok(result)
        })
    }))
}

/// `%TypedArray%.prototype.filter(callback, thisArg)`.
pub(super) extern "C" fn typed_array_filter(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, kind) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (callback, this_arg) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    if !is_callable(callback) {
        return raise("a callback must be a function", "TypeError");
    }
    settle(with_rooted(&[this_value, callback, this_arg], || {
        // The kept elements go into a rooted holder array, since a BigInt element is a heap value.
        let holder = array_of_values(&[]);
        let Some(held) = handle_of(holder) else {
            return Ok(Value::UNDEFINED.to_bits());
        };
        with_rooted(&[holder], || {
            let mut kept = 0usize;
            for index in 0..length {
                let element = typed_array_element_load(this_value, index);
                let verdict = with_rooted(&[element], || {
                    let verdict = call_value(
                        callback,
                        this_arg,
                        &[element, index_value(index), this_value],
                    );
                    if !Value::from_bits(verdict).is_exception()
                        && is_truthy(Value::from_bits(verdict))
                    {
                        with_runtime(|runtime| {
                            runtime
                                .heap
                                .set_element(held, kept, Value::from_bits(element));
                        });
                    }
                    verdict
                });
                if Value::from_bits(verdict).is_exception() {
                    return Err(verdict);
                }
                if is_truthy(Value::from_bits(verdict)) {
                    kept += 1;
                }
            }
            let result = typed_species_create(this_value, kind, &[index_value(kept)])?;
            with_rooted(&[result], || {
                for index in 0..kept {
                    set_typed_or_generic(result, index, element_at(held, index))?;
                }
                Ok(result)
            })
        })
    }))
}

/// `%TypedArray%.prototype.set(source, offset)` — from a typed array (a byte-level copy that
/// tolerates the two views sharing a buffer) or from any array-like.
pub(super) extern "C" fn typed_array_set(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    if !is_typed_array(this_value) {
        return raise("this is not a typed array", "TypeError");
    }
    if typed_array_is_immutable(this_value) {
        return raise("the typed array's buffer is immutable", "TypeError");
    }
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (source, offset_arg) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, source], || {
        let offset = integer_argument(offset_arg)?;
        if offset < 0.0 {
            return Err(raise("offset is out of bounds", "RangeError"));
        }
        let (target_buffer, target_offset, target_length, target_kind) =
            validate_typed_array(this_value)?;
        if is_typed_array(source) {
            let (source_buffer, source_offset, source_length, source_kind) =
                validate_typed_array(source)?;
            if target_kind.is_bigint() != source_kind.is_bigint() {
                return Err(raise(
                    "cannot mix BigInt and other types, use explicit conversions",
                    "TypeError",
                ));
            }
            if offset == f64::INFINITY || source_length as f64 + offset > target_length as f64 {
                return Err(raise("source is too large", "RangeError"));
            }
            let at = count_of(offset);
            let (Some(from), Some(into)) = (handle_of(source_buffer), handle_of(target_buffer))
            else {
                return Ok(Value::UNDEFINED.to_bits());
            };
            let Some(bytes) = with_runtime(|runtime| {
                runtime
                    .heap
                    .read_bytes(from, source_offset, source_length * source_kind.bytes())
            }) else {
                return Ok(Value::UNDEFINED.to_bits());
            };
            if source_kind == target_kind {
                with_runtime(|runtime| {
                    runtime.heap.write_bytes(
                        into,
                        target_offset + at * target_kind.bytes(),
                        &bytes,
                    );
                });
                return Ok(Value::UNDEFINED.to_bits());
            }
            // Different kinds: every source element decoded from the snapshot taken above (which
            // is what makes a shared buffer safe), then encoded into the target.
            let size = source_kind.bytes();
            let mut out = Vec::with_capacity(source_length * target_kind.bytes());
            for chunk in bytes.chunks_exact(size) {
                let encoded = if source_kind.is_bigint() {
                    target_kind.bigint_to_bytes(&source_kind.read_bigint(chunk))
                } else {
                    target_kind.to_bytes(source_kind.read(chunk))
                };
                out.extend_from_slice(&encoded[..target_kind.bytes()]);
            }
            with_runtime(|runtime| {
                runtime
                    .heap
                    .write_bytes(into, target_offset + at * target_kind.bytes(), &out);
            });
            return Ok(Value::UNDEFINED.to_bits());
        }
        // An array-like: `ToObject`, its length, then each element read and stored in turn.
        if Value::from_bits(source).is_nullish() {
            return Err(raise(
                "cannot convert undefined or null to object",
                "TypeError",
            ));
        }
        let source_length = walk_length(source)?;
        if offset == f64::INFINITY || source_length as f64 + offset > target_length as f64 {
            return Err(raise("source is too large", "RangeError"));
        }
        let at = count_of(offset);
        for index in 0..source_length {
            let element = indexed_get_checked(source, index)?;
            set_typed_or_generic(this_value, at + index, element)?;
        }
        Ok(Value::UNDEFINED.to_bits())
    }))
}

/// `%TypedArray%.prototype.with(index, value)` — a copy of the receiver's kind and length with one
/// element replaced. The value is coerced before the index is checked against the *current*
/// length, and the copy keeps the length read at the start.
pub(super) extern "C" fn typed_array_with(
    _closure: u64,
    this_value: u64,
    _new_target: u64,
    argc: u64,
    argv: *const u64,
) -> u64 {
    let (length, kind) = match receiver(this_value) {
        Ok(parts) => parts,
        Err(thrown) => return thrown,
    };
    // SAFETY: the convention guarantees `argc` readable values at `argv`.
    let (relative, value) = unsafe { (argument(argc, argv, 0), argument(argc, argv, 1)) };
    settle(with_rooted(&[this_value, value], || {
        let relative = integer_or_infinity(relative)?;
        let span = index_number(length);
        let actual = if relative >= 0.0 {
            relative
        } else {
            span + relative
        };
        let coerced = if kind.is_bigint() {
            let big = to_bigint(value);
            if Value::from_bits(big).is_exception() {
                return Err(big);
            }
            big
        } else {
            Value::number(coerce_number_strict(value)?).to_bits()
        };
        with_rooted(&[coerced], || {
            let now = typed_array_parts(this_value).map_or(0, |(_, _, now, _)| now);
            if actual < 0.0 || actual >= index_number(now) {
                return Err(raise("invalid or out-of-range index", "RangeError"));
            }
            let actual = count_of(actual);
            let result = typed_array_over_new_buffer(kind, length)?;
            with_rooted(&[result], || {
                for index in 0..length {
                    let element = if index == actual {
                        coerced
                    } else {
                        typed_array_element_load(this_value, index)
                    };
                    set_typed_or_generic(result, index, element)?;
                }
                Ok(result)
            })
        })
    }))
}
