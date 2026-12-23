//! That objects built the same way share a shape, and that the tree does not grow when it
//! should not.
//!
//! The sharing is the entire point — it is what lets an object carry a slot array and no
//! names — so most of these are about *identity* rather than about lookup returning the right
//! answer. A shape system that computed correct slots but handed out a fresh shape per object
//! would pass a naive test suite and be worse than no shape system at all.

use crisol_value::{PropertyKey, Shapes};

fn key(name: &str) -> PropertyKey {
    PropertyKey::new(name)
}

/// Builds `{a, b, c, …}` from the ordinary root.
fn object(shapes: &mut Shapes, names: &[&str]) -> crisol_value::ShapeId {
    let mut shape = shapes.root();
    for name in names {
        shape = shapes.add(shape, &key(name));
    }
    shape
}

// ---- sharing, which is the reason this exists ----------------------------------------

#[test]
fn two_objects_built_the_same_way_share_a_shape() {
    let mut shapes = Shapes::new();
    let first = object(&mut shapes, &["x", "y", "z"]);
    let second = object(&mut shapes, &["x", "y", "z"]);
    assert_eq!(
        first, second,
        "every `{{x, y, z}}` in a program must arrive at one shape"
    );
}

#[test]
fn building_the_same_object_again_adds_no_shapes() {
    let mut shapes = Shapes::new();
    object(&mut shapes, &["x", "y", "z"]);
    let after_first = shapes.count();
    for _ in 0..100 {
        object(&mut shapes, &["x", "y", "z"]);
    }
    assert_eq!(
        shapes.count(),
        after_first,
        "the names were compared when the first object was built and must never be again"
    );
}

#[test]
fn a_prefix_is_shared_with_what_extends_it() {
    let mut shapes = Shapes::new();
    let short = object(&mut shapes, &["x", "y"]);
    let before = shapes.count();
    let long = object(&mut shapes, &["x", "y", "z"]);
    assert_ne!(short, long);
    assert_eq!(
        shapes.count(),
        before + 1,
        "only `z` is new: `{{x, y}}` was already on the way to `{{x, y, z}}`"
    );
}

#[test]
fn assigning_a_property_that_already_exists_does_not_reshape() {
    // The `for (…) obj.x = i` case. Without this the tree grows once per iteration, which is
    // a memory leak shaped like a hidden class.
    let mut shapes = Shapes::new();
    let shape = object(&mut shapes, &["x", "y"]);
    let before = shapes.count();
    let again = shapes.add(shape, &key("x"));
    assert_eq!(again, shape, "assignment is not a transition");
    assert_eq!(shapes.count(), before, "and it allocates no shape");
}

// ---- order, which JavaScript can observe ----------------------------------------------

#[test]
fn property_order_is_part_of_a_shapes_identity() {
    let mut shapes = Shapes::new();
    let forwards = object(&mut shapes, &["x", "y"]);
    let backwards = object(&mut shapes, &["y", "x"]);
    assert_ne!(
        forwards, backwards,
        "`Object.keys` has to produce insertion order, so the two cannot share a shape"
    );
}

#[test]
fn properties_come_back_in_insertion_order() {
    let mut shapes = Shapes::new();
    let shape = object(&mut shapes, &["first", "second", "third"]);
    let names: Vec<String> = shapes
        .properties(shape)
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(names, ["first", "second", "third"]);
}

#[test]
fn slots_are_handed_out_in_insertion_order() {
    let mut shapes = Shapes::new();
    let shape = object(&mut shapes, &["a", "b", "c"]);
    for (at, name) in ["a", "b", "c"].iter().enumerate() {
        let slot = shapes.lookup(shape, &key(name)).expect("present");
        assert_eq!(slot.index() as usize, at, "{name} should be in slot {at}");
    }
}

// ---- lookup ---------------------------------------------------------------------------

#[test]
fn a_name_that_was_never_added_is_not_found() {
    let mut shapes = Shapes::new();
    let shape = object(&mut shapes, &["x", "y"]);
    assert!(shapes.lookup(shape, &key("z")).is_none());
    assert!(shapes.lookup(shapes.root(), &key("x")).is_none());
}

#[test]
fn a_prefix_shape_does_not_see_what_extends_it() {
    // The walk goes rootward only. `{x}` must not find `y` just because `{x, y}` exists.
    let mut shapes = Shapes::new();
    let short = object(&mut shapes, &["x"]);
    let long = object(&mut shapes, &["x", "y"]);
    assert!(shapes.lookup(long, &key("x")).is_some());
    assert!(
        shapes.lookup(short, &key("y")).is_none(),
        "a shape knows its ancestors, not its descendants"
    );
}

#[test]
fn counts_track_the_properties() {
    let mut shapes = Shapes::new();
    assert!(shapes.is_empty(shapes.root()));
    assert_eq!(shapes.len(shapes.root()), 0);
    let shape = object(&mut shapes, &["a", "b", "c"]);
    assert_eq!(shapes.len(shape), 3);
    assert!(!shapes.is_empty(shape));
}

// ---- exotic, which is §3.2's one predictable branch -----------------------------------

#[test]
fn the_two_roots_are_distinct_and_know_which_they_are() {
    let shapes = Shapes::new();
    assert_ne!(shapes.root(), shapes.exotic_root());
    assert!(!shapes.is_exotic(shapes.root()));
    assert!(shapes.is_exotic(shapes.exotic_root()));
}

#[test]
fn exoticness_survives_every_transition() {
    // If it did not, adding a property to a Proxy would quietly turn it into an ordinary
    // object and the fast path would specialise something it must not.
    let mut shapes = Shapes::new();
    let mut shape = shapes.exotic_root();
    for name in ["a", "b", "c"] {
        shape = shapes.add(shape, &key(name));
        assert!(shapes.is_exotic(shape), "still exotic after adding {name}");
    }
    let ordinary = object(&mut shapes, &["a", "b", "c"]);
    assert!(!shapes.is_exotic(ordinary));
    assert_ne!(
        shape, ordinary,
        "the same names from different roots are different shapes"
    );
}

// ---- the key type ----------------------------------------------------------------------

#[test]
fn two_keys_for_the_same_name_are_equal_without_sharing_an_allocation() {
    let one = PropertyKey::new("property");
    let other = PropertyKey::new("property");
    assert_eq!(one, other);
    assert_eq!(one.hash_value(), other.hash_value());
    assert_eq!(one.as_str(), "property");
}

#[test]
fn keys_are_case_sensitive() {
    // `crisol_tree::Atom` has a lowercasing constructor because HTML names are
    // case-insensitive. Applying that here would be a bug: `obj.X` and `obj.x` are
    // different properties.
    assert_ne!(PropertyKey::new("x"), PropertyKey::new("X"));

    let mut shapes = Shapes::new();
    let shape = object(&mut shapes, &["x", "X"]);
    assert_eq!(shapes.len(shape), 2);
    assert_ne!(
        shapes.lookup(shape, &key("x")),
        shapes.lookup(shape, &key("X"))
    );
}

#[test]
fn an_empty_name_is_a_name() {
    // `obj[""]` is legal JavaScript and must not collide with "no property".
    let mut shapes = Shapes::new();
    let shape = shapes.add(shapes.root(), &key(""));
    assert_eq!(shapes.len(shape), 1);
    assert!(shapes.lookup(shape, &key("")).is_some());
    assert!(shapes.lookup(shapes.root(), &key("")).is_none());
}

/// An internal slot's key (D-435) is a property of its own: no string — its own spelling included —
/// and no symbol or private name addresses it, and two slots of the same name are one property.
#[test]
fn an_internal_slot_is_not_the_property_its_name_spells() {
    let slot = PropertyKey::internal("__target");
    assert_eq!(slot, PropertyKey::internal("__target"));
    assert_ne!(slot, key("__target"));
    assert_ne!(slot, PropertyKey::internal("__boundThis"));
    assert!(slot.is_internal() && slot.is_private() && slot.is_symbol());
    assert!(slot.symbol_address().is_none());
    assert!(!key("__target").is_internal());

    let mut shapes = Shapes::new();
    let with_slot = shapes.add(shapes.root(), &slot);
    assert!(shapes.lookup(with_slot, &key("__target")).is_none());
    let both = shapes.add(with_slot, &key("__target"));
    assert_ne!(
        shapes.lookup(both, &slot),
        shapes.lookup(both, &key("__target"))
    );
}

// ---- large shapes answer from a chain table (D-443) -----------------------------------

/// Every shape along a long chain, and along a branch taken from its middle, answers exactly its
/// own properties: an ancestor sharing its descendant's table must not see the descendant's keys,
/// and a branch must not see the keys of the chain it left.
#[test]
fn a_long_chain_and_its_branches_each_see_only_their_own_properties() {
    let mut shapes = Shapes::new();
    let names: Vec<String> = (0..200).map(|index| format!("p{index}")).collect();
    let mut chain = vec![shapes.root()];
    for name in &names {
        let next = shapes.add(*chain.last().expect("a root"), &key(name));
        chain.push(next);
    }
    // A branch off the 100-property shape, whose table the chain has already extended past it.
    let mut branch = chain[100];
    for index in 0..60 {
        branch = shapes.add(branch, &key(&format!("q{index}")));
    }
    for (count, shape) in chain.iter().enumerate() {
        for (index, name) in names.iter().enumerate() {
            let found = shapes.lookup(*shape, &key(name)).map(|slot| slot.index());
            let expected = (index < count).then(|| u32::try_from(index).expect("small"));
            assert_eq!(found, expected, "p{index} on the {count}-property shape");
        }
        assert_eq!(shapes.lookup(*shape, &key("q0")), None);
    }
    for (index, name) in names.iter().enumerate() {
        let found = shapes.lookup(branch, &key(name)).map(|slot| slot.index());
        let expected = (index < 100).then(|| u32::try_from(index).expect("small"));
        assert_eq!(found, expected, "p{index} on the branch");
    }
    for index in 0..60u32 {
        let found = shapes.lookup(branch, &key(&format!("q{index}")));
        assert_eq!(found.map(|slot| slot.index()), Some(100 + index));
    }
}

// ---- attributes a shape fixes, the cell shape and compact transitions (D-478) -----------

const READ_ONLY: crisol_value::Attributes = crisol_value::Attributes {
    writable: false,
    enumerable: false,
    configurable: true,
    accessor: false,
};

#[test]
fn a_property_added_with_other_attributes_is_another_transition() {
    let mut shapes = Shapes::new();
    let root = shapes.root();
    let plain = shapes.add(root, &key("length"));
    let fixed = shapes.add_with(root, &key("length"), READ_ONLY);
    assert_ne!(
        plain, fixed,
        "`{{length}}` by assignment must not reach a function's shape"
    );
    assert_eq!(shapes.add_with(root, &key("length"), READ_ONLY), fixed);
    assert_eq!(shapes.add(root, &key("length")), plain);
    let slot = shapes.lookup(fixed, &key("length")).expect("added");
    assert_eq!(shapes.attributes(fixed, slot), READ_ONLY);
    assert_eq!(
        shapes.attributes(plain, slot),
        crisol_value::Attributes::DATA
    );
}

#[test]
fn what_a_shape_fixes_carries_to_the_shapes_made_from_it() {
    let mut shapes = Shapes::new();
    let named = shapes.add_with(shapes.root(), &key("length"), READ_ONLY);
    let named = shapes.add_with(named, &key("name"), READ_ONLY);
    let grown = shapes.add(named, &key("extra"));
    let table = shapes.fixed_attributes();
    for name in ["length", "name"] {
        let slot = shapes.lookup(grown, &key(name)).expect("inherited");
        assert_eq!(shapes.attributes(grown, slot), READ_ONLY, "{name}");
        assert_eq!(table.attribute(grown, slot.index()), Some(READ_ONLY));
    }
    let extra = shapes.lookup(grown, &key("extra")).expect("added");
    assert_eq!(
        shapes.attributes(grown, extra),
        crisol_value::Attributes::DATA
    );
    assert!(table.fixes(grown));
    assert!(!table.fixes(object(&mut shapes, &["a", "b"])));
}

#[test]
fn every_table_reserves_the_cell_shape() {
    for _ in 0..3 {
        let mut shapes = Shapes::new();
        let cell = shapes.cell();
        assert_eq!(cell.local(), crisol_value::CELL_LOCAL);
        assert_eq!(shapes.add(shapes.root(), &key("value")), cell);
        assert_eq!(
            shapes.lookup(cell, &key("value")).map(|slot| slot.index()),
            Some(0)
        );
    }
}

#[test]
fn a_shape_with_many_transitions_finds_each_of_them() {
    let mut shapes = Shapes::new();
    let root = shapes.root();
    // Past the short list into the map, with a fixed-attribute transition among them.
    let targets: Vec<_> = (0..40)
        .map(|index| shapes.add(root, &key(&format!("k{index}"))))
        .collect();
    let fixed = shapes.add_with(root, &key("k3"), READ_ONLY);
    let count = shapes.count();
    for (index, target) in targets.iter().enumerate() {
        assert_eq!(shapes.add(root, &key(&format!("k{index}"))), *target);
    }
    assert_eq!(shapes.add_with(root, &key("k3"), READ_ONLY), fixed);
    assert_ne!(fixed, targets[3]);
    assert_eq!(shapes.count(), count, "no transition was made twice");
}
