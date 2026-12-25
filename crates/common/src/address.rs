//! Postal/contact addresses for form autofill (Chrome's address profiles):
//! what a form field stands for and the values one saved address holds.

/// What a form field of an address or contact form stands for (the tokens
/// of `autocomplete`, HTML §4.10.18.7.1). Payment fields are not among
/// them: Lumen never saves cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressField {
    FullName,
    GivenName,
    FamilyName,
    Organization,
    /// The whole street address, lines separated by `\n`.
    Street,
    Line1,
    Line2,
    City,
    Region,
    PostalCode,
    Country,
    Email,
    Tel,
}

impl AddressField {
    const KEYS: [(AddressField, &'static str); 13] = [
        (AddressField::FullName, "name"),
        (AddressField::GivenName, "given-name"),
        (AddressField::FamilyName, "family-name"),
        (AddressField::Organization, "organization"),
        (AddressField::Street, "street-address"),
        (AddressField::Line1, "address-line1"),
        (AddressField::Line2, "address-line2"),
        (AddressField::City, "address-level2"),
        (AddressField::Region, "address-level1"),
        (AddressField::PostalCode, "postal-code"),
        (AddressField::Country, "country-name"),
        (AddressField::Email, "email"),
        (AddressField::Tel, "tel"),
    ];

    /// The field's `autocomplete` token.
    pub fn token(self) -> &'static str {
        AddressField::KEYS
            .iter()
            .find(|(f, _)| *f == self)
            .map_or("", |(_, k)| k)
    }

    /// The field of an (ASCII-lowercase) `autocomplete` token.
    pub fn from_token(token: &str) -> Option<AddressField> {
        if token == "country" {
            return Some(AddressField::Country);
        }
        AddressField::KEYS
            .iter()
            .find(|(_, k)| *k == token)
            .map(|&(f, _)| f)
    }
}

/// The values of one address, at most one per field. Its `Debug` shows
/// which fields are set, never their values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Address(Vec<(AddressField, String)>);

impl Address {
    /// Set `field` unless it is set already.
    pub fn add(&mut self, field: AddressField, value: String) {
        if !value.is_empty() && self.stored(field).is_none() {
            self.0.push((field, value));
        }
    }

    /// Set `field` to `value` in place of what [`Address::get`] has for it
    /// (with an empty value: nothing).
    pub fn replace(&mut self, field: AddressField, value: &str) {
        use AddressField as F;
        if self.get(field).unwrap_or_default() == value {
            return;
        }
        if matches!(field, F::Line1 | F::Line2) {
            self.split_street();
        }
        // The wholes and parts the value would otherwise contradict.
        let gone: &[F] = match field {
            F::FullName => &[F::GivenName, F::FamilyName],
            F::GivenName | F::FamilyName => &[F::FullName],
            F::Street => &[F::Line1, F::Line2],
            _ => &[],
        };
        self.0.retain(|(f, _)| *f != field && !gone.contains(f));
        self.add(field, value.to_owned());
    }

    /// Hold the street as its lines.
    pub fn split_street(&mut self) {
        let lines = [AddressField::Line1, AddressField::Line2].map(|f| (f, self.get(f)));
        if self.stored(AddressField::Street).is_some() {
            self.0.retain(|(f, _)| {
                !matches!(
                    f,
                    AddressField::Street | AddressField::Line1 | AddressField::Line2
                )
            });
            for (field, value) in lines {
                self.add(field, value.unwrap_or_default());
            }
        }
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (AddressField, &str)> {
        self.0.iter().map(|(f, v)| (*f, v.as_str()))
    }

    fn stored(&self, field: AddressField) -> Option<&str> {
        self.iter().find(|&(f, _)| f == field).map(|(_, v)| v)
    }

    /// The value for a form field: as stored, else derived from the parts
    /// (a full name from given and family name, street lines from the whole
    /// street address, and back).
    pub fn get(&self, field: AddressField) -> Option<String> {
        use AddressField as F;
        if let Some(v) = self.stored(field) {
            return Some(v.to_owned());
        }
        let join = |a, b, sep: &str| match (self.stored(a), self.stored(b)) {
            (Some(a), Some(b)) => Some(format!("{a}{sep}{b}")),
            (a, b) => a.or(b).map(str::to_owned),
        };
        match field {
            F::FullName => join(F::GivenName, F::FamilyName, " "),
            F::GivenName => {
                let name = self.stored(F::FullName)?.trim();
                Some(name.rsplit_once(' ').map_or(name, |(g, _)| g).to_owned())
            }
            F::FamilyName => {
                let name = self.stored(F::FullName)?.trim();
                name.rsplit_once(' ').map(|(_, f)| f.to_owned())
            }
            F::Street => join(F::Line1, F::Line2, "\n"),
            F::Line1 => self
                .stored(F::Street)?
                .lines()
                .next()
                .map(|l| l.trim().to_owned()),
            F::Line2 => {
                let rest: Vec<&str> = self
                    .stored(F::Street)?
                    .lines()
                    .skip(1)
                    .map(str::trim)
                    .collect();
                (!rest.is_empty()).then(|| rest.join(", "))
            }
            _ => None,
        }
    }
}

impl std::fmt::Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(k, _)| k))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_and_wholes_stand_in_for_each_other() {
        let mut a = Address::default();
        a.add(AddressField::FullName, "Ada King Lovelace".into());
        a.add(AddressField::Street, "12 Dock St\nFlat 3".into());
        a.add(AddressField::FullName, "ignored".into());
        let get = |f| a.get(f).unwrap_or_default();
        assert_eq!(get(AddressField::GivenName), "Ada King");
        assert_eq!(get(AddressField::FamilyName), "Lovelace");
        assert_eq!(get(AddressField::Line1), "12 Dock St");
        assert_eq!(get(AddressField::Line2), "Flat 3");
        assert_eq!(a.get(AddressField::City), None);
        assert!(!format!("{a:?}").contains("Ada"), "values stay out of logs");

        let mut b = Address::default();
        b.add(AddressField::GivenName, "Ada".into());
        b.add(AddressField::FamilyName, "Lovelace".into());
        b.add(AddressField::Line1, "12 Dock St".into());
        assert_eq!(
            b.get(AddressField::FullName).as_deref(),
            Some("Ada Lovelace")
        );
        assert_eq!(b.get(AddressField::Street).as_deref(), Some("12 Dock St"));

        a.replace(AddressField::Line2, "");
        a.replace(AddressField::GivenName, "Ada");
        assert_eq!(a.get(AddressField::Street).as_deref(), Some("12 Dock St"));
        assert_eq!(a.get(AddressField::FullName).as_deref(), Some("Ada"));
        b.replace(AddressField::FullName, "Ada Lovelace");
        assert_eq!(b.len(), 3, "the same name keeps its parts");
        b.replace(AddressField::FullName, "Ada Maria King");
        assert_eq!(b.get(AddressField::FamilyName).as_deref(), Some("King"));
    }
}
