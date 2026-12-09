// The fake people, employers and organisations behind every fixture.
//
// Everything here is invented. Where the UK reserves a value for examples we use it,
// so nothing can collide with a real record:
// - NI numbers start with "QQ" (HMRC's example prefix, never issued).
// - Phone numbers are in Ofcom's drama range 07700 900000–900999.
// - Postcodes use "ZZ99", which is not a real postcode area.
// Names and organisations carry obviously made-up words (Fixture, Sampleton, Exampleford).

export interface Person {
  /** Short id used in file names. */
  id: string;
  fullName: string;
  givenNames: string;
  surname: string;
  dateOfBirth: string; // ISO
  nationality: string;
  niNumber: string;
  phone: string;
  addressLines: string[];
  passportNumber: string;
  /** The previous passport, expired; used only for the expired-passport distractor. */
  oldPassportNumber: string;
  drivingLicenceNumber: string;
  brpNumber: string;
  shareCode: string;
  employer: Employer;
  previousEmployer: Employer;
  jobTitle: string;
  annualSalary: number; // pounds
  bank: { name: string; sortCode: string; accountNumber: string };
  utility: string;
  council: string;
  councilTaxAccount: string;
  landlord: string;
  monthlyRent: number;
}

export interface Employer {
  name: string;
  payeRef: string;
  addressLines: string[];
}

export const PEOPLE: Person[] = [
  {
    id: "jordan",
    fullName: "Jordan Fixture",
    givenNames: "JORDAN",
    surname: "FIXTURE",
    dateOfBirth: "1991-04-17",
    nationality: "Republic of Exampleland",
    niNumber: "QQ 12 34 56 A",
    phone: "07700 900123",
    addressLines: ["Flat 4, 12 Testing Lane", "Exampleford", "ZZ99 1AA"],
    passportNumber: "990001234",
    oldPassportNumber: "990000412",
    drivingLicenceNumber: "FIXTU904171J99ZZ",
    brpNumber: "ZX9000012",
    shareCode: "WQ7 R2K 9TZ",
    employer: {
      name: "Brightwater Widgets Ltd (fictional)",
      payeRef: "999/BW00001",
      addressLines: ["1 Sprocket Way", "Exampleford", "ZZ99 2BB"],
    },
    previousEmployer: {
      name: "Old Mill Sample Co (fictional)",
      payeRef: "999/OM00002",
      addressLines: ["7 Mill Row", "Sampleton", "ZZ99 3CC"],
    },
    jobTitle: "Data Analyst",
    annualSalary: 42000,
    bank: { name: "Northgate Example Bank", sortCode: "99-00-01", accountNumber: "00012345" },
    utility: "Lumen Energy Test Co",
    council: "Exampleford Borough Council (fictional)",
    councilTaxAccount: "EX-0040012",
    landlord: "Kettle Homes Sample Lettings",
    monthlyRent: 1350,
  },
  {
    id: "priya",
    fullName: "Priya Sampleton",
    givenNames: "PRIYA",
    surname: "SAMPLETON",
    dateOfBirth: "1987-11-02",
    nationality: "Federation of Testovia",
    niNumber: "QQ 98 76 54 C",
    phone: "07700 900456",
    addressLines: ["27 Placeholder Road", "Sampleton", "ZZ99 4DD"],
    passportNumber: "990005678",
    oldPassportNumber: "990000856",
    drivingLicenceNumber: "SAMPL861027P99ZZ",
    brpNumber: "ZX9000034",
    shareCode: "HT4 M8N 2QX",
    employer: {
      name: "Quillfeather Analytics plc (fictional)",
      payeRef: "999/QA00003",
      addressLines: ["Unit 3, Mock Business Park", "Sampleton", "ZZ99 5EE"],
    },
    previousEmployer: {
      name: "Harbour Lights Demo Ltd (fictional)",
      payeRef: "999/HL00004",
      addressLines: ["22 Quay Street", "Exampleford", "ZZ99 6FF"],
    },
    jobTitle: "Senior Nurse Practitioner",
    annualSalary: 51500,
    bank: { name: "Crestline Sample Building Society", sortCode: "99-00-02", accountNumber: "00067890" },
    utility: "Riverbend Water & Power Test Ltd",
    council: "Sampleton District Council (fictional)",
    councilTaxAccount: "SM-0077031",
    landlord: "A. Notreal (fictional landlord)",
    monthlyRent: 1180,
  },
];

/**
 * Jordan's housemate. Not an owner: they exist only so a bank statement in their name can sit
 * in Jordan's folder, at the same address (the "statement for another person" distractor).
 * Same reserved formats as PEOPLE.
 */
export const HOUSEMATE: Person = {
  id: "alex",
  fullName: "Alex Mockridge",
  givenNames: "ALEX",
  surname: "MOCKRIDGE",
  dateOfBirth: "1993-08-09",
  nationality: "Republic of Exampleland",
  niNumber: "QQ 55 44 33 B",
  phone: "07700 900789",
  addressLines: PEOPLE[0].addressLines,
  passportNumber: "990009012",
  oldPassportNumber: "990000930",
  drivingLicenceNumber: "MOCKR908093A99ZZ",
  brpNumber: "ZX9000056",
  shareCode: "PL3 X7V 5KD",
  employer: {
    name: "Tinder Box Example Studio Ltd (fictional)",
    payeRef: "999/TB00005",
    addressLines: ["9 Kiln Yard", "Exampleford", "ZZ99 7GG"],
  },
  previousEmployer: {
    name: "Lantern Street Demo Cafe (fictional)",
    payeRef: "999/LS00006",
    addressLines: ["3 Lantern Street", "Sampleton", "ZZ99 8HH"],
  },
  jobTitle: "Illustrator",
  annualSalary: 33600,
  bank: { name: "Northgate Example Bank", sortCode: "99-00-01", accountNumber: "00099012" },
  utility: PEOPLE[0].utility,
  council: PEOPLE[0].council,
  councilTaxAccount: "EX-0040013",
  landlord: PEOPLE[0].landlord,
  monthlyRent: 1350,
};
