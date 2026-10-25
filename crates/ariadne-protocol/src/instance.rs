#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchIntent {
    pub scheme: Box<str>,
    pub link: Box<str>,
}

pub fn parse(arguments: &[String], scheme_by_option: &[(&str, &str)]) -> Option<LaunchIntent> {
    arguments.iter().enumerate().find_map(|(i, argument)| {
        scheme_by_option.iter().find_map(|&(option, scheme)| {
            let value = if argument == option {
                arguments.get(i + 1).map(String::as_str)
            } else {
                argument
                    .strip_prefix(option)
                    .and_then(|rest| rest.strip_prefix('='))
            };
            value
                .filter(|value| !value.trim().is_empty())
                .map(|value| LaunchIntent {
                    scheme: scheme.into(),
                    link: value.into(),
                })
        })
    })
}
