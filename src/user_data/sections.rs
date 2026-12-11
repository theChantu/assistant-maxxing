//! Every feature's part of the archive, in the order restore recreates them: a section comes after
//! the sections it refers to. Clearing before a restore walks the list backwards.

use super::section::Section;

pub(crate) static SECTIONS: &[&dyn Section] = &[
    &crate::conversation::archive::Section,
    &crate::memory::archive::Section,
    &crate::reminder::archive::Section,
    &crate::follow_up::archive::Section,
    &crate::moment::archive::Section,
    &crate::mood::archive::Section,
    &crate::todo::archive::Section,
    &crate::automation::archive::Section,
    &crate::project::archive::Section,
    &crate::skill::archive::Section,
    &crate::companion::archive::Section,
    &crate::calendar::archive::Section,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_has_its_own_name_and_table() {
        let mut names = std::collections::HashSet::new();
        let mut tables = std::collections::HashSet::new();
        for section in SECTIONS {
            assert!(names.insert(section.name()), "{} twice", section.name());
            assert!(tables.insert(section.table()), "{} twice", section.table());
        }
    }
}
